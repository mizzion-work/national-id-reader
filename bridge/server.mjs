import http from "node:http";
import iconv from "iconv-lite";
import pcsclite from "pcsclite";

const PORT = Number(process.env.PORT || 38500);
const pcsc = pcsclite();
const readers = new Map();

const CARD_COMMANDS = {
  citizenId: [0x00, 0x04, 0x0d],
  fullNameTh: [0x00, 0x11, 0x64],
  fullNameEn: [0x00, 0x75, 0x64],
  birthDate: [0x00, 0xd9, 0x08],
  gender: [0x00, 0xe1, 0x01],
  issuer: [0x00, 0xf6, 0x64],
  issueDate: [0x01, 0x67, 0x08],
  expiryDate: [0x01, 0x6f, 0x08],
  address: [0x15, 0x79, 0x64],
};

pcsc.on("reader", (reader) => {
  const state = { reader, cardPresent: false, protocol: null };
  readers.set(reader.name, state);
  console.log(`Reader connected: ${reader.name}`);

  reader.on("status", (status) => {
    const changes = reader.state ^ status.state;
    if (changes & reader.SCARD_STATE_PRESENT && status.state & reader.SCARD_STATE_PRESENT) {
      state.cardPresent = true;
    }
    if (changes & reader.SCARD_STATE_EMPTY && status.state & reader.SCARD_STATE_EMPTY) {
      state.cardPresent = false;
      state.protocol = null;
    }
    reader.state = status.state;
  });

  reader.on("end", () => {
    readers.delete(reader.name);
    console.log(`Reader removed: ${reader.name}`);
  });

  reader.on("error", (error) => console.error(`${reader.name}:`, error.message));
});

pcsc.on("error", (error) => console.error("PC/SC:", error.message));

function activeReader() {
  return [...readers.values()].find((entry) => entry.cardPresent) ?? [...readers.values()][0] ?? null;
}

function connect(reader) {
  return new Promise((resolve, reject) => {
    reader.connect({ share_mode: reader.SCARD_SHARE_SHARED }, (error, protocol) => {
      if (error) reject(error);
      else resolve(protocol);
    });
  });
}

function disconnect(reader) {
  return new Promise((resolve) => {
    reader.disconnect(reader.SCARD_LEAVE_CARD, () => resolve());
  });
}

function transmit(reader, protocol, bytes, responseLength = 258) {
  return new Promise((resolve, reject) => {
    reader.transmit(Buffer.from(bytes), responseLength, protocol, (error, data) => {
      if (error) reject(error);
      else resolve(data);
    });
  });
}

function assertResponse(data, label) {
  if (!data || data.length < 2) throw new Error(`${label}: invalid response`);
  const sw1 = data[data.length - 2];
  const sw2 = data[data.length - 1];
  if (sw1 !== 0x90 || sw2 !== 0x00) {
    throw new Error(`${label}: card returned ${sw1.toString(16).padStart(2, "0")}${sw2.toString(16).padStart(2, "0")}`);
  }
  return data.subarray(0, -2);
}

async function selectThaiId(reader, protocol) {
  const response = await transmit(
    reader,
    protocol,
    [0x00, 0xa4, 0x04, 0x00, 0x08, 0xa0, 0x00, 0x00, 0x00, 0x54, 0x48, 0x00, 0x01],
  );
  const sw1 = response[response.length - 2];
  if (sw1 === 0x61) {
    await transmit(reader, protocol, [0x00, 0xc0, 0x00, 0x00, response[response.length - 1]]);
    return;
  }
  assertResponse(response, "Select Thai ID application");
}

async function readBinary(reader, protocol, [p1, p2, length], label) {
  const commandResponse = await transmit(reader, protocol, [0x80, 0xb0, p1, p2, 0x02, 0x00, length]);
  const sw1 = commandResponse[commandResponse.length - 2];
  const sw2 = commandResponse[commandResponse.length - 1];

  if (sw1 === 0x61 || (sw1 === 0x90 && sw2 === 0x00 && commandResponse.length <= 2)) {
    const expected = sw1 === 0x61 && sw2 > 0 ? sw2 : length;
    const data = await transmit(reader, protocol, [0x00, 0xc0, 0x00, 0x00, expected]);
    return assertResponse(data, label);
  }
  return assertResponse(commandResponse, label);
}

function decode(buffer) {
  return iconv
    .decode(buffer, "tis620")
    .replace(/\0/g, "")
    .replace(/#/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function parts(value) {
  const items = value.split(/\s+/).filter(Boolean);
  return {
    title: items[0] ?? "",
    firstName: items[1] ?? "",
    lastName: items.slice(2).join(" "),
  };
}

function isoCardDate(value) {
  const digits = value.replace(/\D/g, "").slice(0, 8);
  return digits.length === 8 ? `${digits.slice(0, 4)}-${digits.slice(4, 6)}-${digits.slice(6, 8)}` : value;
}

async function readThaiIdCard() {
  const entry = activeReader();
  if (!entry) throw new Error("ไม่พบเครื่องอ่านบัตร");
  if (!entry.cardPresent) throw new Error("ไม่พบบัตรประชาชนในเครื่องอ่าน");

  const { reader } = entry;
  const protocol = await connect(reader);
  try {
    await selectThaiId(reader, protocol);
    const values = {};
    for (const [key, command] of Object.entries(CARD_COMMANDS)) {
      values[key] = decode(await readBinary(reader, protocol, command, key));
    }
    const th = parts(values.fullNameTh);
    const en = parts(values.fullNameEn);
    const gender = values.gender === "1" ? "ชาย / Male" : values.gender === "2" ? "หญิง / Female" : values.gender;

    return {
      citizenId: values.citizenId,
      titleTh: th.title,
      firstNameTh: th.firstName,
      lastNameTh: th.lastName,
      titleEn: en.title,
      firstNameEn: en.firstName,
      lastNameEn: en.lastName,
      birthDate: isoCardDate(values.birthDate),
      gender,
      issuer: values.issuer,
      issueDate: isoCardDate(values.issueDate),
      expiryDate: isoCardDate(values.expiryDate),
      address: values.address,
      readAt: new Date().toISOString(),
    };
  } finally {
    await disconnect(reader);
  }
}

function corsHeaders() {
  return {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "Content-Type",
    "Access-Control-Allow-Private-Network": "true",
    "Cache-Control": "no-store",
  };
}

function send(res, status, payload) {
  res.writeHead(status, { ...corsHeaders(), "Content-Type": "application/json; charset=utf-8" });
  res.end(JSON.stringify(payload));
}

const server = http.createServer(async (req, res) => {
  if (req.method === "OPTIONS") {
    res.writeHead(204, corsHeaders());
    return res.end();
  }

  if (req.method === "GET" && (req.url === "/status" || req.url === "/health")) {
    const entry = activeReader();
    return send(res, 200, {
      service: "online",
      readerConnected: Boolean(entry),
      cardPresent: Boolean(entry?.cardPresent),
      readerName: entry?.reader.name,
    });
  }

  if (req.method === "POST" && req.url === "/read") {
    try {
      return send(res, 200, await readThaiIdCard());
    } catch (error) {
      console.error("Read failed:", error.message);
      return send(res, 422, { error: error.message || "ไม่สามารถอ่านบัตรได้" });
    }
  }

  return send(res, 404, { error: "Not found" });
});

server.listen(PORT, "127.0.0.1", () => {
  console.log(`Thai ID Local Bridge running at http://127.0.0.1:${PORT}`);
  console.log("Keep this window open while using the webpage.");
});

function shutdown() {
  server.close(() => pcsc.close());
}

process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
