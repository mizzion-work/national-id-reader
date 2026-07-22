use std::{
    env,
    net::SocketAddr,
    sync::{Arc, Mutex},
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
use tokio::task;
use tower_http::cors::{AllowOrigin, CorsLayer};

const DEFAULT_PORT: u16 = 38_500;
const THAI_ID_AID: &[u8] = &[
    0x00, 0xa4, 0x04, 0x00, 0x08, 0xa0, 0x00, 0x00, 0x00, 0x54, 0x48, 0x00, 0x01,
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
    title_th: String,
    first_name_th: String,
    last_name_th: String,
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

    let state = AppState {
        pcsc_lock: Arc::new(Mutex::new(())),
    };

    let app = Router::new()
        .route("/health", get(status_handler))
        .route("/status", get(status_handler))
        .route("/read", post(read_handler))
        .with_state(state)
        .layer(cors_layer());

    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Unable to listen on http://{address}: {error}");
            std::process::exit(1);
        }
    };

    println!("Thai ID Rust Bridge running at http://{address}");
    println!("Keep this window open while using the webpage.");

    if let Err(error) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("Server error: {error}");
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
            origin
                .to_str()
                .is_ok_and(|value| allowed_origins.iter().any(|allowed| allowed == value))
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([CONTENT_TYPE])
        .allow_private_network(true)
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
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
            eprintln!("Status task failed: {error}");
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
        Ok(Ok(card)) => no_store(Json(card)).into_response(),
        Ok(Err(error)) => {
            eprintln!("Read failed: {error}");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                no_store(Json(ErrorResponse {
                    error: friendly_error(&error),
                })),
            )
                .into_response()
        }
        Err(error) => {
            eprintln!("Read task failed: {error}");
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
            eprintln!("PC/SC unavailable: {error}");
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
            eprintln!("Unable to list readers: {error}");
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
        .connect(reader.as_c_str(), ShareMode::Shared, Protocols::T0)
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
            eprintln!("{error}; reconnecting and retrying the complete card read once");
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

    println!(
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

    let (title_th, first_name_th, last_name_th) = split_name(&raw.full_name_th);
    let (title_en, first_name_en, last_name_en) = split_name(&raw.full_name_en);
    let gender = match raw.gender.as_str() {
        "1" => "ชาย / Male".to_owned(),
        "2" => "หญิง / Female".to_owned(),
        _ => raw.gender,
    };

    let card_data = CardData {
        citizen_id: raw.citizen_id,
        title_th,
        first_name_th,
        last_name_th,
        title_en,
        first_name_en,
        last_name_en,
        birth_date: iso_card_date(&raw.birth_date),
        gender,
        issuer: raw.issuer,
        issue_date: iso_card_date(&raw.issue_date),
        expiry_date: iso_card_date(&raw.expiry_date),
        address: raw.address,
        read_at: Utc::now().to_rfc3339(),
    };

    Ok(card_data)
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
                eprintln!(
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
            eprintln!(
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
            0x00 => None,
            0x01..=0x7f => Some(char::from(*byte)),
            0xa1..=0xda => char::from_u32(0x0e01 + u32::from(*byte - 0xa1)),
            0xdf..=0xfb => char::from_u32(0x0e3f + u32::from(*byte - 0xdf)),
            _ => Some('\u{fffd}'),
        })
        .collect();

    decoded
        .replace('#', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_name(value: &str) -> (String, String, String) {
    let mut parts = value.split_whitespace();
    let title = parts.next().unwrap_or_default().to_owned();
    let first_name = parts.next().unwrap_or_default().to_owned();
    let last_name = parts.collect::<Vec<_>>().join(" ");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_tis620_thai_text_and_separators() {
        let bytes = [0xb9, 0xd2, 0xc2, 0x23, 0xca, 0xc1, 0xaa, 0xd2, 0xc2];
        assert_eq!(decode_tis620(&bytes), "นาย สมชาย");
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
}
