mod activity;
mod tui;

use std::{
    env,
    io::IsTerminal,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::{
        HeaderValue, Method, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use pcsc::{Context, Protocols, Scope, ShareMode};
use serde::Serialize;
use tokio::{sync::Notify, task};
use tower_http::cors::{AllowOrigin, CorsLayer};

use activity::{log_error, log_info, log_success, log_warn};

const DEFAULT_PORT: u16 = 38_500;
const THAI_ID_AID: &[u8] = &[
    0x00, 0xa4, 0x04, 0x00, 0x08, 0xa0, 0x00, 0x00, 0x00, 0x54, 0x48, 0x00, 0x01,
];
const EMV_PSE: &[u8] = b"1PAY.SYS.DDF01";
const KNOWN_EMV_AIDS: &[&[u8]] = &[
    &[0xA0, 0x00, 0x00, 0x00, 0x03, 0x10, 0x10],       // Visa
    &[0xA0, 0x00, 0x00, 0x00, 0x03, 0x20, 0x10],       // Visa Electron
    &[0xA0, 0x00, 0x00, 0x00, 0x03, 0x20, 0x20],       // V PAY
    &[0xA0, 0x00, 0x00, 0x00, 0x04, 0x10, 0x10],       // Mastercard
    &[0xA0, 0x00, 0x00, 0x00, 0x04, 0x30, 0x60],       // Maestro
    &[0xA0, 0x00, 0x00, 0x00, 0x65, 0x10, 0x10],       // JCB
    &[0xA0, 0x00, 0x00, 0x00, 0x25, 0x01],             // American Express
    &[0xA0, 0x00, 0x00, 0x03, 0x33, 0x01, 0x01, 0x01], // UnionPay
];

const CARD_COMMANDS: [(&str, ReadCommand); 9] = [
    ("citizenId", ReadCommand::new(0x00, 0x04, 0x0d)),
    ("fullNameTh", ReadCommand::new(0x00, 0x11, 0x64)),
    ("fullNameEn", ReadCommand::new(0x00, 0x75, 0x64)),
    ("birthDate", ReadCommand::new(0x00, 0xd9, 0x08)),
    ("gender", ReadCommand::new(0x00, 0xe1, 0x01)),
    ("issuer", ReadCommand::new(0x00, 0xf6, 0x64)),
    ("issueDate", ReadCommand::new(0x01, 0x67, 0x08)),
    ("expiryDate", ReadCommand::new(0x01, 0x6f, 0x08)),
    ("address", ReadCommand::new(0x15, 0x79, 0x64)),
];

#[derive(Clone, Copy)]
struct ReadCommand {
    p1: u8,
    p2: u8,
    length: u8,
}

impl ReadCommand {
    const fn new(p1: u8, p2: u8, length: u8) -> Self {
        Self { p1, p2, length }
    }
}

#[derive(Clone)]
struct AppState {
    pcsc_lock: Arc<Mutex<()>>,
}

#[derive(Debug)]
struct BridgeError {
    message: String,
    pcsc_error: Option<pcsc::Error>,
}

impl BridgeError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            pcsc_error: None,
        }
    }

    fn pcsc(label: impl AsRef<str>, error: pcsc::Error) -> Self {
        Self {
            message: format!("{}: {error}", label.as_ref()),
            pcsc_error: Some(error),
        }
    }

    fn is_not_transacted(&self) -> bool {
        self.pcsc_error == Some(pcsc::Error::NotTransacted)
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BridgeError {}

impl From<pcsc::Error> for BridgeError {
    fn from(error: pcsc::Error) -> Self {
        Self::pcsc("PC/SC operation failed", error)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReaderStatus {
    service: &'static str,
    reader_connected: bool,
    card_present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reader_name: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CardData {
    citizen_id: String,
    full_name_th: String,
    title_th: String,
    first_name_th: String,
    last_name_th: String,
    full_name_en: String,
    title_en: String,
    first_name_en: String,
    last_name_en: String,
    birth_date: String,
    gender: String,
    issuer: String,
    issue_date: String,
    expiry_date: String,
    address: String,
    read_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EmvCardData {
    application: String,
    network: String,
    aid: String,
    cardholder_name: String,
    masked_pan: String,
    expiry_date: String,
    read_at: String,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Default)]
struct RawCardData {
    citizen_id: String,
    full_name_th: String,
    full_name_en: String,
    birth_date: String,
    gender: String,
    issuer: String,
    issue_date: String,
    expiry_date: String,
    address: String,
}

#[tokio::main]
async fn main() {
    let port = env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let address = SocketAddr::from(([127, 0, 0, 1], port));

    // Only drive the ratatui dashboard when attached to a real terminal;
    // otherwise (piped output, service manager, web session) run headless and
    // echo the activity log to stdout.
    let use_dashboard = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
    if !use_dashboard {
        activity::global().set_echo(true);
    }

    let pcsc_lock = Arc::new(Mutex::new(()));
    let state = AppState {
        pcsc_lock: pcsc_lock.clone(),
    };

    let app = Router::new()
        .route("/health", get(status_handler))
        .route("/status", get(status_handler))
        .route("/read", post(read_handler))
        .route("/read-emv", post(read_emv_handler))
        .with_state(state)
        .layer(cors_layer());

    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Unable to listen on http://{address}: {error}");
            std::process::exit(1);
        }
    };

    log_info!("Thai ID bridge listening on http://{address}");
    log_info!("Keep this window open while using the webpage.");

    let shutdown = Arc::new(Notify::new());
    let alive = Arc::new(AtomicBool::new(true));

    let server_shutdown = shutdown.clone();
    let server_alive = alive.clone();
    let server = tokio::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                server_shutdown.notified().await;
            })
            .await;
        if let Err(error) = result {
            log_error!("Server error: {error}");
        }
        // If the server ever stops on its own, release the dashboard too.
        server_alive.store(false, Ordering::SeqCst);
    });

    if use_dashboard {
        run_dashboard(address, pcsc_lock, alive.clone(), &shutdown).await;
    } else if tokio::signal::ctrl_c().await.is_ok() {
        shutdown.notify_one();
    }

    let _ = server.await;
}

/// Launch the reader-status poller and the ratatui dashboard, returning once the
/// user quits (or the server stops). Signals the server to shut down on exit.
async fn run_dashboard(
    address: SocketAddr,
    pcsc_lock: Arc<Mutex<()>>,
    alive: Arc<AtomicBool>,
    shutdown: &Notify,
) {
    let reader = Arc::new(Mutex::new(tui::ReaderSnapshot::default()));

    // Poll the reader roughly once a second on a background thread so the UI
    // stays responsive. Skip the poll while a read holds the PC/SC lock.
    let poll_reader = reader.clone();
    let poll_lock = pcsc_lock.clone();
    let poll_alive = alive.clone();
    thread::spawn(move || {
        while poll_alive.load(Ordering::SeqCst) {
            if let Ok(_guard) = poll_lock.try_lock() {
                let status = reader_status();
                let snapshot = tui::ReaderSnapshot {
                    initialized: true,
                    reader_connected: status.reader_connected,
                    card_present: status.card_present,
                    reader_name: status.reader_name,
                };
                drop(_guard);
                *poll_reader
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
            }
            thread::sleep(Duration::from_millis(1000));
        }
    });

    let shared = tui::Shared {
        addr: address,
        reader,
        alive: alive.clone(),
    };

    let result = task::spawn_blocking(move || tui::run(shared)).await;

    alive.store(false, Ordering::SeqCst);
    shutdown.notify_one();

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("Dashboard error: {error}"),
        Err(error) => eprintln!("Dashboard task failed: {error}"),
    }
}

fn cors_layer() -> CorsLayer {
    let mut allowed_origins = vec![
        "http://localhost:3000".to_owned(),
        "http://127.0.0.1:3000".to_owned(),
        "https://thai-id-reader-local.baramee1407.chatgpt.site".to_owned(),
    ];

    if let Ok(configured) = env::var("THAI_ID_ALLOWED_ORIGINS") {
        allowed_origins.extend(
            configured
                .split(',')
                .map(str::trim)
                .filter(|origin| !origin.is_empty())
                .map(str::to_owned),
        );
    }

    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            origin.to_str().is_ok_and(|value| {
                is_mizzion_origin(value) || allowed_origins.iter().any(|allowed| allowed == value)
            })
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([CONTENT_TYPE])
        .allow_private_network(true)
}

/// Allow any mizzion.work app without per-origin whitelisting: the origin's
/// host must be `mizzion.work` or a `*.mizzion.work` subdomain. Port is
/// ignored; both http and https are accepted (the host suffix is the gate).
fn is_mizzion_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', ':']).next().unwrap_or("");
    host == "mizzion.work" || host.ends_with(".mizzion.work")
}

async fn status_handler(State(state): State<AppState>) -> Response {
    let result = task::spawn_blocking(move || {
        let _guard = state
            .pcsc_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reader_status()
    })
    .await;
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            log_error!("Status task failed: {error}");
            ReaderStatus {
                service: "online",
                reader_connected: false,
                card_present: false,
                reader_name: None,
            }
        }
    };

    no_store(Json(status)).into_response()
}

async fn read_handler(State(state): State<AppState>) -> Response {
    match task::spawn_blocking(move || {
        let _guard = state
            .pcsc_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read_thai_id_card()
    })
    .await
    {
        Ok(Ok(card)) => {
            activity::global().record_read(true);
            log_success!("Read Thai ID card for {}", card.citizen_id);
            no_store(Json(card)).into_response()
        }
        Ok(Err(error)) => {
            activity::global().record_read(false);
            log_error!("Read failed: {error}");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                no_store(Json(ErrorResponse {
                    error: friendly_error(&error),
                })),
            )
                .into_response()
        }
        Err(error) => {
            activity::global().record_read(false);
            log_error!("Read task failed: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                no_store(Json(ErrorResponse {
                    error: "บริการอ่านบัตรเกิดข้อผิดพลาด".to_owned(),
                })),
            )
                .into_response()
        }
    }
}

async fn read_emv_handler(State(state): State<AppState>) -> Response {
    match task::spawn_blocking(move || {
        let _guard = state
            .pcsc_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read_emv_card()
    })
    .await
    {
        Ok(Ok(card)) => {
            activity::global().record_emv(true);
            log_success!("Read {} payment card", card.network);
            no_store(Json(card)).into_response()
        }
        Ok(Err(error)) => {
            activity::global().record_emv(false);
            log_error!("EMV read failed: {error}");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                no_store(Json(ErrorResponse {
                    error: friendly_emv_error(&error),
                })),
            )
                .into_response()
        }
        Err(error) => {
            activity::global().record_emv(false);
            log_error!("EMV read task failed: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                no_store(Json(ErrorResponse {
                    error: "Payment-card reader service failed".to_owned(),
                })),
            )
                .into_response()
        }
    }
}

fn no_store<T>(body: T) -> ([(axum::http::HeaderName, HeaderValue); 1], T) {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        body,
    )
}

fn reader_status() -> ReaderStatus {
    let context = match Context::establish(Scope::User) {
        Ok(context) => context,
        Err(error) => {
            log_warn!("PC/SC unavailable: {error}");
            return ReaderStatus {
                service: "online",
                reader_connected: false,
                card_present: false,
                reader_name: None,
            };
        }
    };

    let readers = match context.list_readers_owned() {
        Ok(readers) => readers,
        Err(error) => {
            log_warn!("Unable to list readers: {error}");
            return ReaderStatus {
                service: "online",
                reader_connected: false,
                card_present: false,
                reader_name: None,
            };
        }
    };

    let Some(reader) = readers.first() else {
        return ReaderStatus {
            service: "online",
            reader_connected: false,
            card_present: false,
            reader_name: None,
        };
    };

    let card_present = context
        .connect(reader.as_c_str(), ShareMode::Shared, Protocols::ANY)
        .is_ok();

    ReaderStatus {
        service: "online",
        reader_connected: true,
        card_present,
        reader_name: Some(reader.to_string_lossy().into_owned()),
    }
}

fn read_thai_id_card() -> Result<CardData, BridgeError> {
    match read_thai_id_card_once() {
        Err(error) if error.is_not_transacted() => {
            log_warn!("{error}; reconnecting and retrying the complete card read once");
            thread::sleep(Duration::from_millis(150));
            read_thai_id_card_once()
        }
        result => result,
    }
}

fn read_thai_id_card_once() -> Result<CardData, BridgeError> {
    let context = Context::establish(Scope::User)
        .map_err(|error| BridgeError::new(format!("PC/SC unavailable: {error}")))?;
    let readers = context
        .list_readers_owned()
        .map_err(|error| BridgeError::new(format!("Unable to list readers: {error}")))?;

    if readers.is_empty() {
        return Err(BridgeError::new("No smart-card reader found"));
    }

    let mut selected = None;
    let mut connection_error = None;
    for reader in &readers {
        match context.connect(reader.as_c_str(), ShareMode::Exclusive, Protocols::T0) {
            Ok(card) => {
                selected = Some(card);
                break;
            }
            Err(pcsc::Error::NoSmartcard) => {}
            Err(error) => connection_error = Some(error),
        }
    }

    let card = match selected {
        Some(card) => card,
        None => {
            return Err(match connection_error {
                Some(error) => BridgeError::pcsc("Unable to connect to card using T=0", error),
                None => BridgeError::new("No card found in the reader"),
            });
        }
    };
    let status = card
        .status2_owned()
        .map_err(|error| BridgeError::pcsc("Unable to read card status", error))?;
    let atr = status.atr().to_vec();
    let response_p2 = response_p2_from_atr(&atr);

    log_info!(
        "Reading card using ATR {} and GET RESPONSE P2={response_p2:02X}",
        hex_bytes(&atr)
    );

    // The ACR40U may incorrectly negotiate this T=0 Thai ID card as T=1 when
    // Protocols::ANY is used. An exclusive T=0 connection provides uninterrupted
    // access for the complete APDU sequence without a separate transaction.
    select_thai_id(&card, response_p2)?;

    let mut raw = RawCardData::default();
    for (field, command) in CARD_COMMANDS {
        let value = decode_tis620(&read_binary(&card, command, field, response_p2)?);
        match field {
            "citizenId" => raw.citizen_id = value,
            "fullNameTh" => raw.full_name_th = value,
            "fullNameEn" => raw.full_name_en = value,
            "birthDate" => raw.birth_date = value,
            "gender" => raw.gender = value,
            "issuer" => raw.issuer = value,
            "issueDate" => raw.issue_date = value,
            "expiryDate" => raw.expiry_date = value,
            "address" => raw.address = value,
            _ => unreachable!("all card fields are handled"),
        }
    }

    // Thai ID names use `#` as a component delimiter (often a doubled `##`
    // between given name and surname). Parse those boundaries before producing
    // the normalized full-name compatibility fields returned by the API.
    let (title_th, first_name_th, last_name_th) = split_name(&raw.full_name_th);
    let (title_en, first_name_en, last_name_en) = split_name(&raw.full_name_en);
    let full_name_th = normalize_card_text(&raw.full_name_th);
    let full_name_en = normalize_card_text(&raw.full_name_en);
    let gender = match normalize_card_text(&raw.gender).as_str() {
        "1" => "ชาย / Male".to_owned(),
        "2" => "หญิง / Female".to_owned(),
        _ => normalize_card_text(&raw.gender),
    };

    let card_data = CardData {
        citizen_id: normalize_card_text(&raw.citizen_id),
        full_name_th,
        title_th,
        first_name_th,
        last_name_th,
        full_name_en,
        title_en,
        first_name_en,
        last_name_en,
        birth_date: iso_card_date(&raw.birth_date),
        gender,
        issuer: normalize_card_text(&raw.issuer),
        issue_date: iso_card_date(&raw.issue_date),
        expiry_date: iso_card_date(&raw.expiry_date),
        address: normalize_card_text(&raw.address),
        read_at: Utc::now().to_rfc3339(),
    };

    Ok(card_data)
}

fn connect_emv_card(context: &Context) -> Result<pcsc::Card, BridgeError> {
    let readers = context
        .list_readers_owned()
        .map_err(|error| BridgeError::new(format!("Unable to list readers: {error}")))?;
    if readers.is_empty() {
        return Err(BridgeError::new("No smart-card reader found"));
    }

    let mut connection_error = None;
    for reader in &readers {
        // The ACR40U driver negotiates compatible T=0 payment cards as T=1 when
        // Protocols::ANY is used, causing every APDU to fail with NotTransacted.
        // Explicit T=0 matches the protocol advertised and accepted by the card.
        match context.connect(reader.as_c_str(), ShareMode::Exclusive, Protocols::T0) {
            Ok(card) => return Ok(card),
            Err(pcsc::Error::NoSmartcard) => {}
            Err(error) => connection_error = Some(error),
        }
    }

    Err(match connection_error {
        Some(error) => BridgeError::pcsc("Unable to connect to payment card using T=0", error),
        None => BridgeError::new("No card found in the reader"),
    })
}

fn read_emv_card() -> Result<EmvCardData, BridgeError> {
    let context = Context::establish(Scope::User)
        .map_err(|error| BridgeError::new(format!("PC/SC unavailable: {error}")))?;
    let card = connect_emv_card(&context)?;

    let (aid, mut select_data) = select_emv_application(&card)?;
    let application = find_tag(&select_data, &[0x50])
        .or_else(|| find_tag(&select_data, &[0x9f, 0x12]))
        .map(decode_emv_text)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| network_from_aid(&aid).to_owned());
    let network = network_from_aid(&aid).to_owned();
    let pdol = find_tag(&select_data, &[0x9f, 0x38])
        .map(build_zero_dol)
        .transpose()?
        .unwrap_or_default();
    select_data.fill(0);

    let afl = get_processing_options(&card, &pdol)?;
    let mut cardholder_name = String::new();
    let mut masked_pan = String::new();
    let mut expiry_date = String::new();

    for chunk in afl.chunks_exact(4).take(8) {
        let sfi = chunk[0] >> 3;
        if !(1..=30).contains(&sfi) || chunk[1] == 0 || chunk[2] < chunk[1] {
            continue;
        }
        for record_number in chunk[1]..=chunk[2].min(chunk[1].saturating_add(15)) {
            let mut response = transmit_emv(
                &card,
                &[0x00, 0xb2, record_number, (sfi << 3) | 0x04, 0x00],
                "Read EMV application record",
            )?;
            let (payload, sw1, sw2) = response_parts(&response, "Read EMV application record")?;
            if sw1 == 0x90 && sw2 == 0x00 {
                if cardholder_name.is_empty() {
                    cardholder_name = find_tag(payload, &[0x5f, 0x20])
                        .map(decode_emv_text)
                        .unwrap_or_default();
                }
                if masked_pan.is_empty() {
                    masked_pan = find_tag(payload, &[0x5a])
                        .map(mask_bcd_pan)
                        .unwrap_or_default();
                }
                if expiry_date.is_empty() {
                    expiry_date = find_tag(payload, &[0x5f, 0x24])
                        .map(format_emv_expiry)
                        .unwrap_or_default();
                }
            }
            // READ RECORD responses may contain sensitive EMV tags. Nothing raw is
            // logged or serialized, and the buffer is overwritten after extracting
            // only the explicitly allowed display fields above.
            response.fill(0);
        }
    }

    Ok(EmvCardData {
        application,
        network,
        aid: hex_compact(&aid),
        cardholder_name,
        masked_pan,
        expiry_date,
        read_at: Utc::now().to_rfc3339(),
    })
}

fn select_emv_application(card: &pcsc::Card) -> Result<(Vec<u8>, Vec<u8>), BridgeError> {
    let mut discovered = Vec::new();
    if let Ok(mut pse_data) = select_by_name(card, EMV_PSE, "Select EMV payment directory") {
        if let Some(sfi) = find_tag(&pse_data, &[0x88])
            .and_then(|value| value.first())
            .copied()
        {
            for record in 1..=16 {
                let mut response = transmit_emv(
                    card,
                    &[0x00, 0xb2, record, (sfi << 3) | 0x04, 0x00],
                    "Read EMV directory",
                )?;
                let (payload, sw1, sw2) = response_parts(&response, "Read EMV directory")?;
                if sw1 == 0x6a && sw2 == 0x83 {
                    response.fill(0);
                    break;
                }
                if sw1 == 0x90 && sw2 == 0x00 {
                    collect_tags(payload, &[0x4f], &mut discovered);
                }
                response.fill(0);
            }
        }
        pse_data.fill(0);
    }

    for aid in discovered
        .iter()
        .map(Vec::as_slice)
        .chain(KNOWN_EMV_AIDS.iter().copied())
    {
        if let Ok(data) = select_by_name(card, aid, "Select EMV application") {
            return Ok((aid.to_vec(), data));
        }
    }
    Err(BridgeError::new(
        "No supported EMV payment application was found on the card",
    ))
}

fn select_by_name(card: &pcsc::Card, name: &[u8], label: &str) -> Result<Vec<u8>, BridgeError> {
    if name.len() > u8::MAX as usize {
        return Err(BridgeError::new(format!(
            "{label}: application name is too long"
        )));
    }
    let mut command = vec![0x00, 0xa4, 0x04, 0x00, name.len() as u8];
    command.extend_from_slice(name);
    command.push(0x00);
    let response = transmit_emv(card, &command, label)?;
    assert_success(&response, label)
}

fn get_processing_options(card: &pcsc::Card, pdol: &[u8]) -> Result<Vec<u8>, BridgeError> {
    if pdol.len() > 252 {
        return Err(BridgeError::new("EMV PDOL is too large"));
    }
    let mut command = vec![
        0x80,
        0xa8,
        0x00,
        0x00,
        (pdol.len() + 2) as u8,
        0x83,
        pdol.len() as u8,
    ];
    command.extend_from_slice(pdol);
    command.push(0x00);
    let mut response = transmit_emv(card, &command, "Get EMV processing options")?;
    let payload = assert_success(&response, "Get EMV processing options")?;
    let afl = if payload.first() == Some(&0x80) {
        let length = payload.get(1).copied().unwrap_or(0) as usize;
        payload.get(4..2 + length).unwrap_or_default().to_vec()
    } else {
        find_tag(&payload, &[0x94]).unwrap_or_default().to_vec()
    };
    response.fill(0);
    if afl.is_empty() {
        Err(BridgeError::new(
            "The EMV card did not provide an application file locator",
        ))
    } else {
        Ok(afl)
    }
}

fn transmit_emv(card: &pcsc::Card, command: &[u8], label: &str) -> Result<Vec<u8>, BridgeError> {
    let mut response = transmit(card, command, label)?;
    let (_, sw1, sw2) = response_parts(&response, label)?;
    if sw1 == 0x6c && !command.is_empty() {
        let mut retry = command.to_vec();
        if let Some(last) = retry.last_mut() {
            *last = sw2;
        }
        response.fill(0);
        return transmit(card, &retry, label);
    }
    if sw1 == 0x61 {
        response.fill(0);
        return transmit(card, &[0x00, 0xc0, 0x00, 0x00, sw2], label);
    }
    Ok(response)
}

fn build_zero_dol(dol: &[u8]) -> Result<Vec<u8>, BridgeError> {
    let mut output = Vec::new();
    let mut index = 0;
    while index < dol.len() {
        index += emv_tag_length(&dol[index..])?;
        let length = *dol
            .get(index)
            .ok_or_else(|| BridgeError::new("Invalid EMV data-object list"))?
            as usize;
        index += 1;
        if output.len() + length > 252 {
            return Err(BridgeError::new("EMV data-object list is too large"));
        }
        output.resize(output.len() + length, 0);
    }
    Ok(output)
}

fn find_tag<'a>(data: &'a [u8], wanted: &[u8]) -> Option<&'a [u8]> {
    let mut found = None;
    walk_tlvs(data, 0, &mut |tag, value| {
        if found.is_none() && tag == wanted {
            found = Some(value);
        }
    });
    found
}

fn collect_tags(data: &[u8], wanted: &[u8], output: &mut Vec<Vec<u8>>) {
    walk_tlvs(data, 0, &mut |tag, value| {
        if tag == wanted && !output.iter().any(|existing| existing == value) {
            output.push(value.to_vec());
        }
    });
}

fn walk_tlvs<'a>(mut data: &'a [u8], depth: u8, visitor: &mut impl FnMut(&'a [u8], &'a [u8])) {
    if depth > 8 {
        return;
    }
    while !data.is_empty() {
        let Ok(tag_length) = emv_tag_length(data) else {
            return;
        };
        let Some((&first_length, after_tag)) =
            data.get(tag_length..).and_then(|tail| tail.split_first())
        else {
            return;
        };
        let (value_length, length_bytes) = if first_length & 0x80 == 0 {
            (first_length as usize, 1)
        } else {
            let count = (first_length & 0x7f) as usize;
            if count == 0 || count > 2 || after_tag.len() < count {
                return;
            }
            let length = after_tag[..count]
                .iter()
                .fold(0usize, |value, byte| (value << 8) | *byte as usize);
            (length, 1 + count)
        };
        let value_start = tag_length + length_bytes;
        let Some(value_end) = value_start.checked_add(value_length) else {
            return;
        };
        let Some(value) = data.get(value_start..value_end) else {
            return;
        };
        let tag = &data[..tag_length];
        visitor(tag, value);
        if tag[0] & 0x20 != 0 {
            walk_tlvs(value, depth + 1, visitor);
        }
        data = &data[value_end..];
    }
}

fn emv_tag_length(data: &[u8]) -> Result<usize, BridgeError> {
    let first = *data
        .first()
        .ok_or_else(|| BridgeError::new("Invalid EMV tag"))?;
    if first & 0x1f != 0x1f {
        return Ok(1);
    }
    for (offset, byte) in data.iter().enumerate().skip(1).take(3) {
        if byte & 0x80 == 0 {
            return Ok(offset + 1);
        }
    }
    Err(BridgeError::new("Invalid EMV tag"))
}

fn decode_emv_text(value: &[u8]) -> String {
    value
        .iter()
        .filter(|byte| **byte >= 0x20 && **byte <= 0x7e)
        .map(|byte| char::from(*byte))
        .collect::<String>()
        .trim()
        .replace('/', " ")
}

fn mask_bcd_pan(value: &[u8]) -> String {
    let digits: String = value
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .take_while(|digit| *digit <= 9)
        .map(|digit| char::from(b'0' + digit))
        .collect();
    let last_four = digits
        .get(digits.len().saturating_sub(4)..)
        .unwrap_or_default();
    if last_four.len() == 4 {
        format!("•••• •••• •••• {last_four}")
    } else {
        String::new()
    }
}

fn format_emv_expiry(value: &[u8]) -> String {
    if value.len() < 2 {
        return String::new();
    }
    let year = format!("{:02X}", value[0]);
    let month = format!("{:02X}", value[1]);
    if year.len() == 2 && month.len() == 2 {
        format!("{month}/20{year}")
    } else {
        String::new()
    }
}

fn network_from_aid(aid: &[u8]) -> &'static str {
    if aid.starts_with(&[0xa0, 0x00, 0x00, 0x00, 0x03]) {
        "Visa"
    } else if aid.starts_with(&[0xa0, 0x00, 0x00, 0x00, 0x04]) {
        "Mastercard"
    } else if aid.starts_with(&[0xa0, 0x00, 0x00, 0x00, 0x65]) {
        "JCB"
    } else if aid.starts_with(&[0xa0, 0x00, 0x00, 0x00, 0x25]) {
        "American Express"
    } else if aid.starts_with(&[0xa0, 0x00, 0x00, 0x03, 0x33]) {
        "UnionPay"
    } else {
        "EMV"
    }
}

fn hex_compact(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

fn select_thai_id(card: &pcsc::Card, response_p2: u8) -> Result<(), BridgeError> {
    let response = transmit(card, THAI_ID_AID, "Select Thai ID application")?;
    let (payload, sw1, sw2) = response_parts(&response, "Select Thai ID application")?;

    if sw1 == 0x61 {
        let expected = if sw2 == 0 { 0xff } else { sw2 };
        get_response(card, response_p2, expected, "Select Thai ID application")?;
        return Ok(());
    }

    if sw1 != 0x90 || sw2 != 0x00 {
        return Err(card_status_error("Select Thai ID application", sw1, sw2));
    }

    let _ = payload;
    Ok(())
}

fn read_binary(
    card: &pcsc::Card,
    command: ReadCommand,
    label: &str,
    response_p2: u8,
) -> Result<Vec<u8>, BridgeError> {
    let response = transmit(
        card,
        &[
            0x80,
            0xb0,
            command.p1,
            command.p2,
            0x02,
            0x00,
            command.length,
        ],
        label,
    )?;
    let (payload, sw1, sw2) = response_parts(&response, label)?;

    if sw1 == 0x61 || (sw1 == 0x90 && sw2 == 0x00 && payload.is_empty()) {
        let expected = if sw1 == 0x61 && sw2 > 0 {
            sw2
        } else {
            command.length
        };
        return get_response(card, response_p2, expected, label);
    }

    if sw1 != 0x90 || sw2 != 0x00 {
        return Err(card_status_error(label, sw1, sw2));
    }

    Ok(payload.to_vec())
}

fn get_response(
    card: &pcsc::Card,
    response_p2: u8,
    expected: u8,
    label: &str,
) -> Result<Vec<u8>, BridgeError> {
    let primary = [0x00, 0xc0, 0x00, response_p2, expected];
    match transmit(card, &primary, &format!("{label} GET RESPONSE")) {
        Ok(response) => match assert_success(&response, label) {
            Ok(payload) => Ok(payload),
            Err(primary_error) => {
                let alternate = [0x00, 0xc0, 0x00, response_p2 ^ 0x01, expected];
                log_warn!(
                    "{primary_error}; retrying GET RESPONSE with P2={:02X}",
                    alternate[3]
                );
                let response =
                    transmit(card, &alternate, &format!("{label} alternate GET RESPONSE"))?;
                assert_success(&response, label)
            }
        },
        Err(primary_error) if primary_error.is_not_transacted() => {
            let alternate = [0x00, 0xc0, 0x00, response_p2 ^ 0x01, expected];
            log_warn!(
                "{primary_error}; retrying GET RESPONSE with P2={:02X}",
                alternate[3]
            );
            let response = transmit(card, &alternate, &format!("{label} alternate GET RESPONSE"))?;
            assert_success(&response, label)
        }
        Err(error) => Err(error),
    }
}

fn transmit(card: &pcsc::Card, command: &[u8], label: &str) -> Result<Vec<u8>, BridgeError> {
    let mut response = [0u8; pcsc::MAX_BUFFER_SIZE];
    let received = card
        .transmit(command, &mut response)
        .map_err(|error| BridgeError::pcsc(format!("{label} [{}]", hex_bytes(command)), error))?;
    Ok(received.to_vec())
}

fn response_p2_from_atr(atr: &[u8]) -> u8 {
    if atr.starts_with(&[0x3b, 0x67]) {
        0x01
    } else {
        0x00
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn response_parts<'a>(response: &'a [u8], label: &str) -> Result<(&'a [u8], u8, u8), BridgeError> {
    if response.len() < 2 {
        return Err(BridgeError::new(format!("{label}: invalid card response")));
    }

    let payload_length = response.len() - 2;
    Ok((
        &response[..payload_length],
        response[payload_length],
        response[payload_length + 1],
    ))
}

fn assert_success(response: &[u8], label: &str) -> Result<Vec<u8>, BridgeError> {
    let (payload, sw1, sw2) = response_parts(response, label)?;
    if sw1 == 0x90 && sw2 == 0x00 {
        Ok(payload.to_vec())
    } else {
        Err(card_status_error(label, sw1, sw2))
    }
}

fn card_status_error(label: &str, sw1: u8, sw2: u8) -> BridgeError {
    BridgeError::new(format!("{label}: card returned {sw1:02x}{sw2:02x}"))
}

fn decode_tis620(bytes: &[u8]) -> String {
    let decoded: String = bytes
        .iter()
        .filter_map(|byte| match *byte {
            0x00 | 0xff => None,
            0x01..=0x7f => Some(char::from(*byte)),
            0xa1..=0xda => char::from_u32(0x0e01 + u32::from(*byte - 0xa1)),
            0xdf..=0xfb => char::from_u32(0x0e3f + u32::from(*byte - 0xdf)),
            _ => Some('\u{fffd}'),
        })
        .collect();

    decoded.trim().to_owned()
}

fn normalize_card_text(value: &str) -> String {
    value
        .replace('#', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_name(value: &str) -> (String, String, String) {
    let parts = if value.contains('#') {
        value
            .split('#')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
    } else {
        value.split_whitespace().collect::<Vec<_>>()
    };
    let title = parts.first().copied().unwrap_or_default().to_owned();
    let first_name = parts.get(1).copied().unwrap_or_default().to_owned();
    let last_name = parts.get(2..).unwrap_or_default().join(" ");
    (title, first_name, last_name)
}

fn iso_card_date(value: &str) -> String {
    let digits: String = value.chars().filter(char::is_ascii_digit).take(8).collect();

    if digits.len() == 8 {
        format!("{}-{}-{}", &digits[0..4], &digits[4..6], &digits[6..8])
    } else {
        value.to_owned()
    }
}

fn friendly_error(error: &BridgeError) -> String {
    let message = error.to_string();
    if message.contains("No smart-card reader") {
        "ไม่พบเครื่องอ่านบัตร".to_owned()
    } else if message.contains("No card found") {
        "ไม่พบบัตรประชาชนในเครื่องอ่าน".to_owned()
    } else if message.contains("PC/SC unavailable") {
        "ไม่สามารถเชื่อมต่อบริการ Smart Card ของระบบได้".to_owned()
    } else {
        format!("ไม่สามารถอ่านบัตรได้: {message}")
    }
}

fn friendly_emv_error(error: &BridgeError) -> String {
    let message = error.to_string();
    if message.contains("No smart-card reader") {
        "ไม่พบเครื่องอ่านบัตร / Smart-card reader not found".to_owned()
    } else if message.contains("No card found") {
        "ไม่พบบัตรในเครื่องอ่าน / No card found in the reader".to_owned()
    } else if message.contains("No supported EMV") {
        "ไม่พบแอปพลิเคชัน EMV ที่รองรับบนบัตรนี้ / No supported EMV application found".to_owned()
    } else if message.contains("PC/SC unavailable") {
        "ไม่สามารถเชื่อมต่อบริการ Smart Card ของระบบได้".to_owned()
    } else {
        format!("ไม่สามารถอ่านบัตร EMV ได้: {message}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mizzion_origin_matches_apex_and_subdomains_only() {
        // Allowed: apex + any subdomain, any scheme, with or without port.
        assert!(is_mizzion_origin("https://mizzion.work"));
        assert!(is_mizzion_origin("https://hope.mizzion.work"));
        assert!(is_mizzion_origin("https://cards.mizzion.work"));
        assert!(is_mizzion_origin("https://a.b.mizzion.work"));
        assert!(is_mizzion_origin("http://hope.mizzion.work:8080"));
        // Rejected: look-alikes that must not bypass the host-suffix gate.
        assert!(!is_mizzion_origin("https://mizzion.work.evil.com"));
        assert!(!is_mizzion_origin("https://evilmizzion.work"));
        assert!(!is_mizzion_origin("https://notmizzion.work"));
        assert!(!is_mizzion_origin("https://mizzion.work@evil.com"));
        assert!(!is_mizzion_origin("ftp://hope.mizzion.work"));
        assert!(!is_mizzion_origin("mizzion.work"));
    }

    #[test]
    fn decodes_tis620_thai_text_and_separators() {
        let bytes = [0xb9, 0xd2, 0xc2, 0x23, 0xca, 0xc1, 0xaa, 0xd2, 0xc2];
        assert_eq!(decode_tis620(&bytes), "นาย#สมชาย");
        assert_eq!(normalize_card_text(&decode_tis620(&bytes)), "นาย สมชาย");
    }

    #[test]
    fn splits_name_without_losing_compound_surname() {
        assert_eq!(
            split_name("MR SOMCHAI TEST FAMILY"),
            (
                "MR".to_owned(),
                "SOMCHAI".to_owned(),
                "TEST FAMILY".to_owned()
            )
        );
        assert_eq!(
            split_name("นาย#สมชาย##ทดสอบ ใจดี"),
            ("นาย".to_owned(), "สมชาย".to_owned(), "ทดสอบ ใจดี".to_owned())
        );
    }

    #[test]
    fn formats_card_date() {
        assert_eq!(iso_card_date("25350418"), "2535-04-18");
        assert_eq!(iso_card_date("unknown"), "unknown");
    }

    #[test]
    fn parses_successful_apdu_response() {
        assert_eq!(
            assert_success(&[0x31, 0x32, 0x33, 0x90, 0x00], "test").unwrap(),
            b"123"
        );
    }

    #[test]
    fn chooses_get_response_variant_from_atr() {
        assert_eq!(response_p2_from_atr(&[0x3b, 0x67, 0x00]), 0x01);
        assert_eq!(response_p2_from_atr(&[0x3b, 0x68, 0x00]), 0x00);
    }

    #[test]
    fn parses_nested_emv_tlv() {
        let data = [
            0x70, 0x0a, 0x5a, 0x08, 0x41, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1f,
        ];
        assert_eq!(find_tag(&data, &[0x5a]), Some(&data[4..12]));
    }

    #[test]
    fn masks_pan_without_returning_full_number() {
        assert_eq!(
            mask_bcd_pan(&[0x41, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1f]),
            "•••• •••• •••• 1111"
        );
    }

    #[test]
    fn formats_emv_expiry_with_leading_zero_month() {
        assert_eq!(format_emv_expiry(&[0x29, 0x01, 0x31]), "01/2029");
    }

    #[test]
    fn builds_zero_filled_pdol() {
        let pdol = [0x9f, 0x66, 0x04, 0x9f, 0x02, 0x06, 0x9a, 0x03];
        assert_eq!(build_zero_dol(&pdol).unwrap(), vec![0; 13]);
    }

    #[test]
    fn recognizes_payment_network() {
        assert_eq!(
            network_from_aid(&[0xa0, 0x00, 0x00, 0x00, 0x03, 0x10, 0x10]),
            "Visa"
        );
        assert_eq!(network_from_aid(&[0xa0, 0x00, 0x03]), "EMV");
    }
}
