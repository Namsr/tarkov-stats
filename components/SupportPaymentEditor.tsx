"use client";

import Image from "next/image";
import { useEffect, useState } from "react";
import CopyButton from "@/components/CopyButton";
import { useI18n } from "@/lib/i18n/context";
import {
  SUPPORT_QR_INPUT_TYPES,
  SUPPORT_QR_MAX_BYTES,
  normalizeSupportSections,
  type BankCardConfig,
  type CryptoPaymentMethod,
  type DonationService,
  type SupportPaymentConfig,
  type SupportPaymentSection,
} from "@/lib/support-payment-contract";

type T = (key: string, vars?: Record<string, string | number>) => string;
type Mutate = (payload: Record<string, unknown>) => Promise<boolean>;

const PUBLIC_ENDPOINT = "/api/support/payment";
const ADMIN_ENDPOINT = "/api/admin/support-payment";

function isPaymentConfig(value: unknown): value is SupportPaymentConfig {
  if (!value || typeof value !== "object") return false;
  const config = value as Partial<SupportPaymentConfig>;
  return Array.isArray(config.donations)
    && Array.isArray(config.crypto)
    && Boolean(config.bank)
    && typeof config.bank?.number === "string"
    && typeof config.bank?.details === "string";
}

// Older cached responses may omit sections; treat them as visible.
function normalizeConfig(config: SupportPaymentConfig): SupportPaymentConfig {
  return { ...config, sections: normalizeSupportSections(config.sections) };
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      const comma = result.indexOf(",");
      if (comma < 0) reject(new Error("invalid file"));
      else resolve(result.slice(comma + 1));
    };
    reader.onerror = () => reject(reader.error ?? new Error("invalid file"));
    reader.readAsDataURL(file);
  });
}

function checkQrFile(file: File, t: T): string {
  if (!SUPPORT_QR_INPUT_TYPES.includes(file.type as (typeof SUPPORT_QR_INPUT_TYPES)[number])) {
    return t("support.edit.qrType");
  }
  if (file.size > SUPPORT_QR_MAX_BYTES) return t("support.edit.qrTooLarge");
  return "";
}

/**
 * The donation services, bank card and crypto methods. Public visitors get the
 * read-only view; the signed-in ADMIN_GOOGLE_SUB account can flip the same
 * sections into forms. The write route enforces that same subject.
 */
export default function SupportPaymentEditor({ isAdmin, initialConfig }: {
  isAdmin: boolean;
  initialConfig: SupportPaymentConfig | null;
}) {
  const { t } = useI18n();
  const [config, setConfig] = useState<SupportPaymentConfig | null>(initialConfig);
  const [ready, setReady] = useState(false);
  const [settled, setSettled] = useState(false);
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    const request = new AbortController();
    let current = true;
    void fetch(PUBLIC_ENDPOINT, { cache: "no-store", signal: request.signal })
      .then((response) => (response.ok ? response.json() : null))
      .then((body) => {
        if (current && isPaymentConfig(body)) {
          setConfig(normalizeConfig(body));
          setReady(true);
        }
      })
      // The legacy document still supplies its initial defaults. The Rust
      // bundle never embeds payment details: it waits for the public API.
      .catch(() => {})
      .finally(() => { if (current) setSettled(true); });
    return () => { current = false; request.abort(); };
  }, []);

  async function mutate(payload: Record<string, unknown>): Promise<boolean> {
    if (busy) return false;
    setBusy(true);
    setError("");
    try {
      const response = await fetch(ADMIN_ENDPOINT, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
        cache: "no-store",
      });
      const result = (await response.json().catch(() => null)) as { config?: unknown; error?: string } | null;
      if (!response.ok || !isPaymentConfig(result?.config)) {
        setError(result?.error === "qr_too_large" ? t("support.edit.qrTooLarge") : t("support.edit.error"));
        return false;
      }
      setConfig(normalizeConfig(result.config));
      return true;
    } catch {
      setError(t("support.edit.error"));
      return false;
    } finally {
      setBusy(false);
    }
  }

  if (!config) {
    return <p role="status">{t(settled ? "common.loadFailed" : "common.loading")}</p>;
  }

  return (
    <>
      {isAdmin && (
        <div className="support-editor-bar" role="region" aria-label={t("support.edit.region")}>
          <div className="support-editor-bar__copy">
            <strong>{t("support.edit.title")}</strong>
            <span>{editing ? t("support.edit.description") : t("support.edit.locked")}</span>
          </div>
          <button
            type="button"
            className={editing ? "ghost-button" : "tactical-button"}
            disabled={!ready}
            onClick={() => { setEditing((value) => !value); setError(""); }}
          >
            {editing ? t("support.edit.finish") : t("support.edit.start")}
          </button>
        </div>
      )}

      {error && <div className="support-editor-error" role="alert">{error}</div>}

      <DonationsSection config={config} editing={editing} busy={busy} t={t} mutate={mutate} />
      <BankSection config={config} editing={editing} busy={busy} t={t} mutate={mutate} />
      <CryptoSection config={config} editing={editing} busy={busy} t={t} mutate={mutate} />
    </>
  );
}

function SectionVisibility({ section, visible, busy, t, mutate }: {
  section: SupportPaymentSection;
  visible: boolean;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  return (
    <div className="support-editor-section-visibility">
      {!visible && <span>{t("support.edit.sectionHidden")}</span>}
      <button
        type="button"
        className="ghost-button"
        disabled={busy}
        onClick={() => { void mutate({ action: "set_section_visibility", section, visible: !visible }); }}
      >
        {visible ? t("support.edit.hideSection") : t("support.edit.showSection")}
      </button>
    </div>
  );
}

function DonationsSection({ config, editing, busy, t, mutate }: {
  config: SupportPaymentConfig;
  editing: boolean;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  if (!editing && (!config.sections.donations || config.donations.length === 0)) return null;

  return (
    <section aria-labelledby="support-fast">
      <div className="support-editor-section-head">
        <div>
          <p className="section-kicker">{t("support.quickKicker")}</p>
          <h2 id="support-fast" className="section-heading project-section-title">{t("support.quickTitle")}</h2>
        </div>
        {editing && (
          <SectionVisibility section="donations" visible={config.sections.donations} busy={busy} t={t} mutate={mutate} />
        )}
      </div>
      <p className="project-section-copy">{t("support.quickDescription")}</p>

      {editing ? (
        <div className="support-editor-stack">
          {config.donations.length === 0
            ? <p className="admin-empty">{t("support.edit.emptyDonations")}</p>
            : <ul className="support-editor-list">
                {config.donations.map((donation) => (
                  <DonationRow key={donation.id} donation={donation} busy={busy} t={t} mutate={mutate} />
                ))}
              </ul>}
          <DonationCreate busy={busy} t={t} mutate={mutate} />
        </div>
      ) : (
        <div className="donation-links">
          {config.donations.map((donation) => (
            <a
              key={donation.id}
              className="tactical-button"
              href={donation.href}
              target="_blank"
              rel="noopener noreferrer"
            >
              {donation.name}
              <span aria-hidden>↗</span>
            </a>
          ))}
        </div>
      )}
    </section>
  );
}

function DonationRow({ donation, busy, t, mutate }: {
  donation: DonationService;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  const [name, setName] = useState(donation.name);
  const [href, setHref] = useState(donation.href);
  const dirty = name !== donation.name || href !== donation.href;

  async function save() {
    const nextName = name.trim();
    const nextHref = href.trim();
    if (!nextName || !nextHref) return;
    const saved = await mutate({ action: "update_donation", id: donation.id, name: nextName, href: nextHref });
    if (!saved) return;
    setName(nextName);
    setHref(nextHref);
  }

  function remove() {
    if (!window.confirm(t("support.edit.deleteDonation", { name: donation.name }))) return;
    void mutate({ action: "delete_donation", id: donation.id });
  }

  return (
    <li className="support-editor-row">
      <div className="support-editor-row__fields">
        <label>
          <span>{t("support.edit.serviceName")}</span>
          <input value={name} onChange={(event) => setName(event.target.value)} maxLength={60} disabled={busy} />
        </label>
        <label>
          <span>{t("support.edit.serviceLink")}</span>
          <input value={href} onChange={(event) => setHref(event.target.value)} maxLength={300} disabled={busy} />
        </label>
      </div>
      <div className="support-editor-row__actions">
        <button type="button" className="ghost-button" disabled={busy || !dirty || !name.trim() || !href.trim()} onClick={() => { void save(); }}>
          {t("support.edit.save")}
        </button>
        <button type="button" className="ghost-button admin-danger" disabled={busy} onClick={remove}>
          {t("support.edit.delete")}
        </button>
      </div>
    </li>
  );
}

function DonationCreate({ busy, t, mutate }: { busy: boolean; t: T; mutate: Mutate }) {
  const [name, setName] = useState("");
  const [href, setHref] = useState("");

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!name.trim() || !href.trim()) return;
    const saved = await mutate({ action: "create_donation", name: name.trim(), href: href.trim() });
    if (!saved) return;
    setName("");
    setHref("");
  }

  return (
    <form className="support-editor-add" onSubmit={submit}>
      <p className="section-kicker">{t("support.edit.newService")}</p>
      <div className="support-editor-row__fields">
        <label>
          <span>{t("support.edit.serviceName")}</span>
          <input value={name} onChange={(event) => setName(event.target.value)} maxLength={60} placeholder="DonatePay" disabled={busy} />
        </label>
        <label>
          <span>{t("support.edit.serviceLink")}</span>
          <input value={href} onChange={(event) => setHref(event.target.value)} maxLength={300} placeholder="https://" disabled={busy} />
        </label>
      </div>
      <button type="submit" className="tactical-button" disabled={busy || !name.trim() || !href.trim()}>
        {t("support.edit.add")}
      </button>
    </form>
  );
}

function BankSection({ config, editing, busy, t, mutate }: {
  config: SupportPaymentConfig;
  editing: boolean;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  if (!editing && !config.sections.bank) return null;

  if (editing) {
    return (
      <section className="support-editor-panel data-panel" aria-labelledby="support-bank">
        <div className="support-editor-section-head">
          <div>
            <p className="section-kicker">{t("support.bankKicker")}</p>
            <h2 id="support-bank" className="section-heading">{t("support.bankTitle")}</h2>
          </div>
          <SectionVisibility section="bank" visible={config.sections.bank} busy={busy} t={t} mutate={mutate} />
        </div>
        <BankForm bank={config.bank} busy={busy} t={t} mutate={mutate} />
      </section>
    );
  }

  return (
    <section className="bank-card data-panel" aria-labelledby="support-bank">
      <div>
        <p className="section-kicker">{t("support.bankKicker")}</p>
        <h2 id="support-bank" className="section-heading">{t("support.bankTitle")}</h2>
        <p className="bank-card__details">{config.bank.details}</p>
      </div>
      <code>{config.bank.number}</code>
      <CopyButton value={config.bank.number} />
    </section>
  );
}

function BankForm({ bank, busy, t, mutate }: {
  bank: BankCardConfig;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  const [number, setNumber] = useState(bank.number);
  const [details, setDetails] = useState(bank.details);
  const dirty = number !== bank.number || details !== bank.details;

  async function save(event: React.FormEvent) {
    event.preventDefault();
    const nextNumber = number.trim();
    const nextDetails = details.trim();
    if (!nextNumber || !nextDetails) return;
    const saved = await mutate({ action: "update_bank", number: nextNumber, details: nextDetails });
    if (!saved) return;
    setNumber(nextNumber);
    setDetails(nextDetails);
  }

  return (
    <form className="support-editor-stack" onSubmit={save}>
      <div className="support-editor-row__fields">
        <label>
          <span>{t("support.edit.cardNumber")}</span>
          <input value={number} onChange={(event) => setNumber(event.target.value)} maxLength={64} inputMode="numeric" disabled={busy} />
        </label>
        <label>
          <span>{t("support.edit.cardDetails")}</span>
          <input value={details} onChange={(event) => setDetails(event.target.value)} maxLength={160} disabled={busy} />
        </label>
      </div>
      <button type="submit" className="tactical-button" disabled={busy || !dirty || !number.trim() || !details.trim()}>
        {t("support.edit.save")}
      </button>
    </form>
  );
}

function CryptoSection({ config, editing, busy, t, mutate }: {
  config: SupportPaymentConfig;
  editing: boolean;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  if (!editing && (!config.sections.crypto || config.crypto.length === 0)) return null;

  return (
    <section aria-labelledby="support-crypto">
      <div className="support-editor-section-head">
        <div>
          <p className="section-kicker">{t("support.cryptoKicker")}</p>
          <h2 id="support-crypto" className="section-heading project-section-title">{t("support.cryptoTitle")}</h2>
        </div>
        {editing && (
          <SectionVisibility section="crypto" visible={config.sections.crypto} busy={busy} t={t} mutate={mutate} />
        )}
      </div>
      <p className="project-section-copy">{t("support.cryptoDescription")}</p>

      {editing ? (
        <div className="support-editor-stack">
          {config.crypto.length === 0
            ? <p className="admin-empty">{t("support.edit.emptyCrypto")}</p>
            : <ul className="support-editor-list">
                {config.crypto.map((method) => (
                  <CryptoRow key={`${method.id}:${method.qrSrc ?? "none"}`} method={method} busy={busy} t={t} mutate={mutate} />
                ))}
              </ul>}
          <CryptoCreate busy={busy} t={t} mutate={mutate} />
        </div>
      ) : (
        <div className="crypto-grid">
          {config.crypto.map((method) => (
            <CryptoCard key={method.id} method={method} t={t} />
          ))}
        </div>
      )}
    </section>
  );
}

function CryptoCard({ method, t }: { method: CryptoPaymentMethod; t: T }) {
  return (
    <article className="crypto-card data-panel">
      <div className="crypto-card__head">
        <div>
          <span className="section-kicker">{t("support.asset")}</span>
          <h3>{method.asset}</h3>
        </div>
        <div>
          <span>{t("support.network")}</span>
          <strong>{method.network}</strong>
        </div>
      </div>
      <div className={`crypto-card__body${method.qrSrc ? "" : " crypto-card__body--no-qr"}`}>
        {method.qrSrc && (
          <div className="crypto-card__qr">
            <Image
              src={method.qrSrc}
              alt={t("support.qrAlt", { asset: method.asset, network: method.network })}
              width={160}
              height={160}
              unoptimized
            />
          </div>
        )}
        <div className="crypto-card__address">
          <span>{t("support.address")}</span>
          <code>{method.address}</code>
          <CopyButton value={method.address} />
        </div>
      </div>
      <p className="crypto-card__warning">{t("support.networkWarning")}</p>
    </article>
  );
}

function CryptoRow({ method, busy, t, mutate }: {
  method: CryptoPaymentMethod;
  busy: boolean;
  t: T;
  mutate: Mutate;
}) {
  const [asset, setAsset] = useState(method.asset);
  const [network, setNetwork] = useState(method.network);
  const [address, setAddress] = useState(method.address);
  const [qrFile, setQrFile] = useState<File | null>(null);
  const [removeQr, setRemoveQr] = useState(false);
  const [fileError, setFileError] = useState("");
  const [preview, setPreview] = useState<string | null>(null);
  const dirty = asset !== method.asset
    || network !== method.network
    || address !== method.address
    || qrFile !== null
    || removeQr;

  useEffect(() => {
    if (!qrFile) {
      setPreview(null);
      return;
    }
    const url = URL.createObjectURL(qrFile);
    setPreview(url);
    return () => URL.revokeObjectURL(url);
  }, [qrFile]);

  function pickFile(event: React.ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    if (!file) return;
    const problem = checkQrFile(file, t);
    setFileError(problem);
    if (problem) {
      event.target.value = "";
      return;
    }
    setQrFile(file);
    setRemoveQr(false);
  }

  async function save() {
    const nextAsset = asset.trim();
    const nextNetwork = network.trim();
    const nextAddress = address.trim();
    if (!nextAsset || !nextNetwork || !nextAddress) return;
    const payload: Record<string, unknown> = {
      action: "update_crypto",
      id: method.id,
      asset: nextAsset,
      network: nextNetwork,
      address: nextAddress,
    };
    try {
      if (qrFile) payload.qr = await fileToBase64(qrFile);
      else if (removeQr) payload.removeQr = true;
    } catch {
      setFileError(t("support.edit.error"));
      return;
    }
    const saved = await mutate(payload);
    if (!saved) return;
    setAsset(nextAsset);
    setNetwork(nextNetwork);
    setAddress(nextAddress);
    setQrFile(null);
    setRemoveQr(false);
    setFileError("");
  }

  function remove() {
    if (!window.confirm(t("support.edit.deleteCrypto", { asset: method.asset, network: method.network }))) return;
    void mutate({ action: "delete_crypto", id: method.id });
  }

  const image = preview ?? (removeQr ? null : method.qrSrc);

  return (
    <li className="support-editor-row support-editor-row--crypto">
      <div className="support-editor-row__fields">
        <label>
          <span>{t("support.edit.asset")}</span>
          <input value={asset} onChange={(event) => setAsset(event.target.value)} maxLength={16} disabled={busy} />
        </label>
        <label>
          <span>{t("support.edit.network")}</span>
          <input value={network} onChange={(event) => setNetwork(event.target.value)} maxLength={60} disabled={busy} />
        </label>
      </div>
      <label>
        <span>{t("support.edit.address")}</span>
        <input value={address} onChange={(event) => setAddress(event.target.value)} maxLength={200} disabled={busy} />
      </label>
      <div className="support-editor-qr">
        <div className="support-editor-qr__preview">
          {image
            ? <Image src={image} alt="" width={120} height={120} unoptimized />
            : <span>{t("support.edit.qrMissing")}</span>}
        </div>
        <div className="support-editor-qr__actions">
          <label className="ghost-button support-editor-file">
            {t("support.edit.qrUpload")}
            <input
              type="file"
              accept="image/png,image/jpeg,image/webp"
              onChange={pickFile}
              disabled={busy}
            />
          </label>
          {method.qrSrc && (
            <button
              type="button"
              className="ghost-button"
              disabled={busy || removeQr}
              onClick={() => { setRemoveQr(true); setQrFile(null); setFileError(""); }}
            >
              {t("support.edit.qrRemove")}
            </button>
          )}
          {qrFile && <span className="support-editor-file__name">{qrFile.name}</span>}
          {removeQr && <span className="support-editor-file__name">{t("support.edit.qrWillRemove")}</span>}
          {fileError && <span className="support-editor-file__error" role="alert">{fileError}</span>}
        </div>
      </div>
      <div className="support-editor-row__actions">
        <button
          type="button"
          className="ghost-button"
          disabled={busy || !dirty || !asset.trim() || !network.trim() || !address.trim()}
          onClick={() => { void save(); }}
        >
          {t("support.edit.save")}
        </button>
        <button type="button" className="ghost-button admin-danger" disabled={busy} onClick={remove}>
          {t("support.edit.delete")}
        </button>
      </div>
    </li>
  );
}

function CryptoCreate({ busy, t, mutate }: { busy: boolean; t: T; mutate: Mutate }) {
  const [asset, setAsset] = useState("");
  const [network, setNetwork] = useState("");
  const [address, setAddress] = useState("");
  const [qrFile, setQrFile] = useState<File | null>(null);
  const [fileError, setFileError] = useState("");

  function pickFile(event: React.ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    if (!file) return;
    const problem = checkQrFile(file, t);
    setFileError(problem);
    if (problem) {
      event.target.value = "";
      return;
    }
    setQrFile(file);
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    const nextAsset = asset.trim();
    const nextNetwork = network.trim();
    const nextAddress = address.trim();
    if (!nextAsset || !nextNetwork || !nextAddress) return;
    const payload: Record<string, unknown> = {
      action: "create_crypto",
      asset: nextAsset,
      network: nextNetwork,
      address: nextAddress,
    };
    try {
      if (qrFile) payload.qr = await fileToBase64(qrFile);
    } catch {
      setFileError(t("support.edit.error"));
      return;
    }
    const saved = await mutate(payload);
    if (!saved) return;
    setAsset("");
    setNetwork("");
    setAddress("");
    setQrFile(null);
    setFileError("");
  }

  return (
    <form className="support-editor-add" onSubmit={submit}>
      <p className="section-kicker">{t("support.edit.newCrypto")}</p>
      <div className="support-editor-row__fields">
        <label>
          <span>{t("support.edit.asset")}</span>
          <input value={asset} onChange={(event) => setAsset(event.target.value)} maxLength={16} placeholder="USDT" disabled={busy} />
        </label>
        <label>
          <span>{t("support.edit.network")}</span>
          <input value={network} onChange={(event) => setNetwork(event.target.value)} maxLength={60} placeholder="TON" disabled={busy} />
        </label>
      </div>
      <label>
        <span>{t("support.edit.address")}</span>
        <input value={address} onChange={(event) => setAddress(event.target.value)} maxLength={200} disabled={busy} />
      </label>
      <label className="support-editor-file">
        {t("support.edit.qrOptional")}
        <input type="file" accept="image/png,image/jpeg,image/webp" onChange={pickFile} disabled={busy} />
      </label>
      {qrFile && <span className="support-editor-file__name">{qrFile.name}</span>}
      {fileError && <span className="support-editor-file__error" role="alert">{fileError}</span>}
      <button type="submit" className="tactical-button" disabled={busy || !asset.trim() || !network.trim() || !address.trim()}>
        {t("support.edit.add")}
      </button>
    </form>
  );
}
