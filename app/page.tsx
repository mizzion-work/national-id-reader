"use client";

import { useEffect, useMemo, useRef, useState } from "react";

type ReaderStatus = {
  service: "online";
  readerConnected: boolean;
  cardPresent: boolean;
  readerName?: string;
};

type CardData = {
  citizenId: string;
  titleTh: string;
  firstNameTh: string;
  lastNameTh: string;
  titleEn: string;
  firstNameEn: string;
  lastNameEn: string;
  birthDate: string;
  gender: string;
  issuer: string;
  issueDate: string;
  expiryDate: string;
  address: string;
  readAt: string;
};

type ViewState = "checking" | "offline" | "reader-missing" | "waiting" | "reading" | "ready" | "error";

const BRIDGE_URL = "http://127.0.0.1:38500";

const demoData: CardData = {
  citizenId: "1-2345-67890-12-3",
  titleTh: "นางสาว",
  firstNameTh: "ตัวอย่าง",
  lastNameTh: "ทดสอบ",
  titleEn: "MISS",
  firstNameEn: "SAMPLE",
  lastNameEn: "PERSON",
  birthDate: "2535-04-18",
  gender: "หญิง / Female",
  issuer: "กรมการปกครอง",
  issueDate: "2565-09-01",
  expiryDate: "2573-04-17",
  address: "99 ถนนตัวอย่าง แขวงทดสอบ เขตตัวอย่าง กรุงเทพมหานคร",
  readAt: new Date().toISOString(),
};

function formatCitizenId(value: string) {
  const digits = value.replace(/\D/g, "");
  return digits.length === 13
    ? `${digits[0]}-${digits.slice(1, 5)}-${digits.slice(5, 10)}-${digits.slice(10, 12)}-${digits[12]}`
    : value;
}

function formatDate(value: string) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return value || "—";
  const [year, month, day] = value.split("-");
  return `${day}/${month}/${year}`;
}

function Field({ label, value, wide = false }: { label: string; value: string; wide?: boolean }) {
  return (
    <div className={`field ${wide ? "field-wide" : ""}`}>
      <dt>{label}</dt>
      <dd>{value || "—"}</dd>
    </div>
  );
}

export default function Home() {
  const [view, setView] = useState<ViewState>("checking");
  const [status, setStatus] = useState<ReaderStatus | null>(null);
  const [card, setCard] = useState<CardData | null>(null);
  const [message, setMessage] = useState("กำลังตรวจสอบบริการอ่านบัตร…");
  const readingRef = useRef(false);

  async function checkStatus(silent = false) {
    if (readingRef.current) return;
    try {
      const response = await fetch(`${BRIDGE_URL}/status`, { cache: "no-store" });
      if (!response.ok) throw new Error("Bridge unavailable");
      const next = (await response.json()) as ReaderStatus;
      setStatus(next);
      if (!next.readerConnected) {
        setView("reader-missing");
        setMessage("เสียบเครื่องอ่านบัตรเข้ากับคอมพิวเตอร์");
      } else if (!next.cardPresent) {
        setView(card ? "ready" : "waiting");
        setMessage("เชื่อมต่อเครื่องอ่านแล้ว — กรุณาเสียบบัตรประชาชน");
      } else if (!card && view !== "reading" && view !== "error") {
        setView("waiting");
        setMessage("พบบัตรแล้ว กด “อ่านข้อมูลบัตร”");
      }
    } catch {
      setStatus(null);
      if (!silent || !card) {
        setView("offline");
        setMessage("ยังไม่พบบริการอ่านบัตรในเครื่องนี้");
      }
    }
  }

  useEffect(() => {
    checkStatus();
    const timer = window.setInterval(() => checkStatus(true), 2500);
    return () => window.clearInterval(timer);
    // The interval deliberately observes current state through each render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [card, view]);

  async function readCard() {
    readingRef.current = true;
    setView("reading");
    setMessage("กำลังอ่านข้อมูล กรุณาอย่าดึงบัตรออก…");
    try {
      const response = await fetch(`${BRIDGE_URL}/read`, { method: "POST" });
      const payload = await response.json();
      if (!response.ok) throw new Error(payload.error || "ไม่สามารถอ่านบัตรได้");
      setCard(payload as CardData);
      setView("ready");
      setMessage("อ่านข้อมูลสำเร็จ — ข้อมูลอยู่ในเบราว์เซอร์นี้เท่านั้น");
    } catch (error) {
      setView("error");
      setMessage(error instanceof Error ? error.message : "ไม่สามารถอ่านบัตรได้");
    } finally {
      readingRef.current = false;
    }
  }

  function showDemo() {
    setCard({ ...demoData, readAt: new Date().toISOString() });
    setView("ready");
    setMessage("กำลังแสดงข้อมูลตัวอย่าง — ไม่มีข้อมูลจริง");
  }

  function clearCard() {
    setCard(null);
    setView(status?.cardPresent ? "waiting" : status?.readerConnected ? "waiting" : "offline");
    setMessage("ล้างข้อมูลบนหน้าจอแล้ว");
  }

  const stateLabel = useMemo(() => {
    if (view === "reading") return "READING";
    if (view === "ready") return "COMPLETE";
    if (status?.cardPresent) return "CARD FOUND";
    if (status?.readerConnected) return "READER READY";
    return "NOT CONNECTED";
  }, [status, view]);

  const canRead = Boolean(status?.readerConnected && status.cardPresent && view !== "reading");

  return (
    <main>
      <header className="site-header">
        <a className="brand" href="#top" aria-label="Thai ID Reader home">
          <span className="brand-mark" aria-hidden="true"><i /><i /><i /></span>
          <span>THAI ID READER</span>
        </a>
        <div className="privacy-note">
          <span className="privacy-dot" aria-hidden="true" />
          <span>LOCAL ONLY · ข้อมูลไม่ออกจากเครื่อง</span>
        </div>
      </header>

      <section className="hero" id="top">
        <div className="hero-copy">
          <p className="eyebrow">SMART CARD · PC/SC · ACR40U</p>
          <h1>อ่านบัตรประชาชนไทย<br /><em>ง่าย และเป็นส่วนตัว</em></h1>
          <p className="intro">
            เสียบบัตร กดอ่าน และดูข้อมูลได้ทันทีบนหน้าจอ
            ระบบทำงานผ่านบริการในเครื่องของคุณและไม่ส่งข้อมูลขึ้นเซิร์ฟเวอร์
          </p>

          <div className={`status-panel status-${view}`} aria-live="polite">
            <div className="status-icon" aria-hidden="true">
              {view === "reading" ? <span className="spinner" /> : <span className="card-chip">▦</span>}
            </div>
            <div className="status-copy">
              <span className="status-kicker">{stateLabel}</span>
              <strong>{message}</strong>
              {status?.readerName && <small>{status.readerName}</small>}
            </div>
            <span className="status-led" aria-hidden="true" />
          </div>

          <div className="actions">
            <button className="primary-button" onClick={readCard} disabled={!canRead}>
              {view === "reading" ? "กำลังอ่าน…" : "อ่านข้อมูลบัตร"}
              <span aria-hidden="true">→</span>
            </button>
            <button className="text-button" onClick={showDemo}>ดูข้อมูลตัวอย่าง</button>
          </div>

          {view === "offline" && (
            <div className="setup-hint">
              <b>เริ่มใช้งานครั้งแรก</b>
              <span>เปิด Local Reader Bridge ก่อน แล้วหน้านี้จะเชื่อมต่อให้อัตโนมัติ</span>
            </div>
          )}
        </div>

        <aside className="reader-visual" aria-label="ขั้นตอนการใช้งาน">
          <div className="step-label"><span>01</span> CONNECT READER</div>
          <div className="device">
            <div className="device-top">
              <span className="device-brand">ACR</span>
              <span className={`device-light ${status?.readerConnected ? "is-on" : ""}`} />
            </div>
            <div className={`id-card ${status?.cardPresent ? "inserted" : ""}`}>
              <div className="fake-chip"><i /><i /><i /></div>
              <div className="fake-lines"><i /><i /><i /></div>
              <span>บัตรประชาชน</span>
            </div>
            <div className="reader-slot" />
          </div>
          <ol className="steps">
            <li className={status?.readerConnected ? "done" : ""}><span>01</span>เสียบเครื่องอ่าน</li>
            <li className={status?.cardPresent ? "done" : ""}><span>02</span>เสียบบัตรประชาชน</li>
            <li className={view === "ready" ? "done" : ""}><span>03</span>กดอ่านข้อมูล</li>
          </ol>
        </aside>
      </section>

      <section className={`result-section ${card ? "has-data" : ""}`} aria-labelledby="result-title">
        <div className="section-heading">
          <div>
            <p className="eyebrow">RESULT · ผลการอ่านบัตร</p>
            <h2 id="result-title">{card ? "ข้อมูลบนบัตร" : "รอข้อมูลจากบัตร"}</h2>
          </div>
          {card && <button className="clear-button" onClick={clearCard}>ล้างข้อมูล</button>}
        </div>

        {card ? (
          <div className="result-card">
            <div className="result-band">
              <span>เลขประจำตัวประชาชน</span>
              <strong>{formatCitizenId(card.citizenId)}</strong>
            </div>
            <dl className="fields">
              <Field label="ชื่อ–นามสกุล (ไทย)" value={`${card.titleTh}${card.firstNameTh} ${card.lastNameTh}`} wide />
              <Field label="Name (English)" value={`${card.titleEn} ${card.firstNameEn} ${card.lastNameEn}`} wide />
              <Field label="วันเกิด / Date of birth" value={formatDate(card.birthDate)} />
              <Field label="เพศ / Gender" value={card.gender} />
              <Field label="วันออกบัตร / Issue date" value={formatDate(card.issueDate)} />
              <Field label="วันหมดอายุ / Expiry date" value={formatDate(card.expiryDate)} />
              <Field label="ผู้ออกบัตร / Issuer" value={card.issuer} wide />
              <Field label="ที่อยู่ / Address" value={card.address} wide />
            </dl>
            <p className="read-time">อ่านเมื่อ {new Date(card.readAt).toLocaleString("th-TH")}</p>
          </div>
        ) : (
          <div className="empty-result">
            <span aria-hidden="true">▤</span>
            <p>ข้อมูลจะปรากฏตรงนี้หลังจากอ่านบัตรสำเร็จ</p>
          </div>
        )}
      </section>

      <footer>
        <span>THAI ID READER · LOCAL WEB UTILITY</span>
        <span>ไม่บันทึก · ไม่อัปโหลด · ไม่ติดตาม</span>
      </footer>
    </main>
  );
}
