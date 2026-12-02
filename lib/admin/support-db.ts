// Support page content: operator-authored notifications, the donation goal,
// and the editable payment details (services, bank card, crypto wallets).
// The store runs both under Next.js (alias @/types) and plain node --experimental-strip-types.
// Keep the mode contract here so the module stays self-contained in both loaders.
import {
  DEFAULT_SUPPORT_PAYMENT,
  isSupportPaymentSection,
  normalizeSupportSections,
  type BankCardConfig,
  type CryptoPaymentMethod,
  type DonationService,
  type SupportPaymentConfig,
  type SupportPaymentSection,
  type SupportQrImage,
} from "../support-payment.ts";

const PAYMENT_SECTIONS_KEY = "payment_sections";

const NOTIFICATION_LEVELS = ["info", "warn", "danger"] as const;
export type NotificationLevel = (typeof NOTIFICATION_LEVELS)[number];
function isNotificationLevel(value: unknown): value is NotificationLevel {
  return typeof value === "string" && (NOTIFICATION_LEVELS as readonly string[]).includes(value);
}
const NOTIFICATION_LANGUAGES = ["ru", "en", "both"] as const;
export type NotificationLanguage = (typeof NOTIFICATION_LANGUAGES)[number];
export type SupportSiteLanguage = "ru" | "en";
function isNotificationLanguage(value: unknown): value is NotificationLanguage {
  return typeof value === "string" && (NOTIFICATION_LANGUAGES as readonly string[]).includes(value);
}

export interface SupportNotification {
  id: number;
  title: string;
  body: string;
  href: string | null;
  level: NotificationLevel;
  language: NotificationLanguage;
  isActive: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface FundraisingGoal {
  id: number;
  collectedRub: number;
  goalRub: number;
  usdRate: number;
  isActive: boolean;
  updatedAt: number;
}

export interface SupportConfig {
  notifications: SupportNotification[];
  goal: FundraisingGoal | null;
}

export const SUPPORT_SCHEMA = `
CREATE TABLE IF NOT EXISTS support_notifications (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  body TEXT NOT NULL,
  href TEXT,
  level TEXT NOT NULL DEFAULT 'info' CHECK (level IN ('info','warn','danger')),
  language TEXT NOT NULL DEFAULT 'ru' CHECK (language IN ('ru','en','both')),
  is_active INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_support_notifications_active
  ON support_notifications(is_active, id);

CREATE TABLE IF NOT EXISTS support_fundraising_goals (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  collected_rub INTEGER NOT NULL DEFAULT 0,
  goal_rub INTEGER NOT NULL,
  usd_rate REAL NOT NULL DEFAULT 1,
  is_active INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS support_settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS support_donation_links (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  href TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS support_bank_card (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  number TEXT NOT NULL,
  details TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS support_crypto_methods (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  asset TEXT NOT NULL,
  network TEXT NOT NULL,
  address TEXT NOT NULL,
  qr_src TEXT,
  qr_mime TEXT,
  qr_data BLOB,
  qr_revision TEXT,
  sort_order INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
`;

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type SqliteDatabase = any;

export const SUPPORT_MAX_NOTIFICATIONS = 20;
export const SUPPORT_MAX_TITLE = 120;
export const SUPPORT_MAX_BODY = 1000;
export const SUPPORT_MAX_HREF = 300;
export const SUPPORT_MAX_DONATIONS = 12;
export const SUPPORT_MAX_DONATION_NAME = 60;
export const SUPPORT_MAX_BANK_NUMBER = 64;
export const SUPPORT_MAX_BANK_DETAILS = 160;
export const SUPPORT_MAX_CRYPTO = 16;
export const SUPPORT_MAX_CRYPTO_ASSET = 16;
export const SUPPORT_MAX_CRYPTO_NETWORK = 60;
export const SUPPORT_MAX_CRYPTO_ADDRESS = 200;

function supportPath(): string {
  return process.env.ADMIN_ANALYTICS_SQLITE_PATH || "/data/admin-analytics.db";
}

/**
 * Keep notices created before audience targeting visible to both site languages.
 * Fresh databases get the column from SUPPORT_SCHEMA with the "ru" default for new
 * notices; the ALTER path defaults migrated rows to "both" so none disappear.
 */
function migrateNotificationLanguage(db: SqliteDatabase): void {
  // The common path is already migrated. Avoid taking a write lock on every startup.
  const columns = db.prepare("PRAGMA table_info(support_notifications)").all() as { name: string }[];
  if (columns.some((column) => column.name === "language")) return;
  db.exec("BEGIN IMMEDIATE");
  try {
    // Another process may have added the column while this one waited for the lock.
    const current = db.prepare("PRAGMA table_info(support_notifications)").all() as { name: string }[];
    if (!current.some((column) => column.name === "language")) {
      db.exec("ALTER TABLE support_notifications ADD COLUMN language TEXT NOT NULL DEFAULT 'both' CHECK (language IN ('ru','en','both'))");
    }
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

/**
 * The first store open copies the shipped donation details into the database.
 * The marker makes this a one-time event: after the admin deletes a service it
 * stays deleted on every later open.
 */
function seedPaymentDefaults(db: SqliteDatabase): void {
  const marker = db.prepare("SELECT value FROM support_settings WHERE key = 'payment_seeded'").get();
  if (marker) return;
  db.exec("BEGIN IMMEDIATE");
  try {
    const again = db.prepare("SELECT value FROM support_settings WHERE key = 'payment_seeded'").get();
    if (!again) {
      const now = Date.now();
      const insertDonation = db.prepare(
        "INSERT INTO support_donation_links (name, href, sort_order, updated_at) VALUES (?, ?, ?, ?)"
      );
      DEFAULT_SUPPORT_PAYMENT.donations.forEach((item, index) => {
        insertDonation.run(item.name, item.href, index + 1, now);
      });
      db.prepare(
        "INSERT OR IGNORE INTO support_bank_card (id, number, details, updated_at) VALUES (1, ?, ?, ?)"
      ).run(DEFAULT_SUPPORT_PAYMENT.bank.number, DEFAULT_SUPPORT_PAYMENT.bank.details, now);
      const insertCrypto = db.prepare(
        "INSERT INTO support_crypto_methods (asset, network, address, qr_src, sort_order, updated_at) VALUES (?, ?, ?, ?, ?, ?)"
      );
      DEFAULT_SUPPORT_PAYMENT.crypto.forEach((item, index) => {
        insertCrypto.run(item.asset, item.network, item.address, item.qrSrc, index + 1, now);
      });
      db.prepare("INSERT INTO support_settings (key, value, updated_at) VALUES ('payment_seeded', '1', ?)").run(now);
    }
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

function validateId(id: number): void {
  if (!Number.isSafeInteger(id) || id <= 0) throw new TypeError("invalid id");
}

function normalizeText(value: unknown, max: number, field: string): string {
  const text = typeof value === "string" ? value.trim() : "";
  if (!text) throw new TypeError(`${field} is required`);
  if (text.length > max) throw new RangeError(`${field} is too long`);
  return text;
}

/** Notification links are operator-supplied, so restrict them to same-origin paths and https. */
export function normalizeHref(value: unknown): string | null {
  if (value == null) return null;
  if (typeof value !== "string") throw new TypeError("invalid link");
  const text = value.trim();
  if (!text) return null;
  if (text.length > SUPPORT_MAX_HREF) throw new RangeError("link is too long");
  // "//host" is protocol-relative and would leave the origin, so only "/…" counts.
  if (text.startsWith("/")) {
    if (text.startsWith("//") || text.startsWith("/\\")) throw new TypeError("invalid link");
    return text;
  }
  if (!text.startsWith("https://")) throw new TypeError("link must be a path or an https URL");
  return text;
}

function validateLevel(value: unknown): NotificationLevel {
  if (!isNotificationLevel(value)) throw new TypeError("invalid level");
  return value;
}

function validateNotificationLanguage(value: unknown): NotificationLanguage {
  if (!isNotificationLanguage(value)) throw new TypeError("invalid notification language");
  return value;
}

function validateAmount(value: unknown, field: string): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new TypeError(`invalid ${field}`);
  return Math.round(value);
}

function validateRate(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) throw new TypeError("invalid rate");
  return value;
}

function rowNotification(row: Record<string, unknown>): SupportNotification {
  return {
    id: Number(row.id),
    title: String(row.title),
    body: String(row.body),
    href: row.href == null ? null : String(row.href),
    level: isNotificationLevel(row.level) ? row.level : "info",
    language: isNotificationLanguage(row.language) ? row.language : "both",
    isActive: Number(row.is_active) === 1,
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
  };
}

function rowGoal(row: Record<string, unknown>): FundraisingGoal {
  return {
    id: Number(row.id),
    collectedRub: Number(row.collected_rub),
    goalRub: Number(row.goal_rub),
    usdRate: Number(row.usd_rate),
    isActive: Number(row.is_active) === 1,
    updatedAt: Number(row.updated_at),
  };
}

function requiredHref(value: unknown): string {
  const href = normalizeHref(value);
  if (!href) throw new TypeError("link is required");
  return href;
}

function rowDonation(row: Record<string, unknown>): DonationService {
  return {
    id: Number(row.id),
    name: String(row.name),
    href: String(row.href),
  };
}

function rowCrypto(row: Record<string, unknown>): CryptoPaymentMethod {
  const id = Number(row.id);
  const revision = typeof row.qr_revision === "string" ? row.qr_revision : "";
  const uploaded = row.qr_data != null && revision.length > 0;
  return {
    id,
    asset: String(row.asset),
    network: String(row.network),
    address: String(row.address),
    qrSrc: uploaded
      ? `/api/support/qr?id=${id}&v=${revision}`
      : typeof row.qr_src === "string" && row.qr_src
        ? row.qr_src
        : null,
  };
}

function rowBankCard(row: Record<string, unknown> | undefined): BankCardConfig {
  return row
    ? { number: String(row.number), details: String(row.details) }
    : { ...DEFAULT_SUPPORT_PAYMENT.bank };
}

function rowPaymentSections(db: SqliteDatabase) {
  const row = db.prepare("SELECT value FROM support_settings WHERE key = ?").get(PAYMENT_SECTIONS_KEY) as
    | { value: string }
    | undefined;
  if (!row) return { ...DEFAULT_SUPPORT_PAYMENT.sections };
  try {
    return normalizeSupportSections(JSON.parse(row.value));
  } catch {
    return { ...DEFAULT_SUPPORT_PAYMENT.sections };
  }
}

export interface SupportStore {
  listNotifications(): SupportNotification[];
  createNotification(input: { title: string; body: string; href?: string | null; level?: NotificationLevel; language?: NotificationLanguage }): SupportNotification;
  updateNotification(id: number, patch: { title?: string; body?: string; href?: string | null; level?: NotificationLevel; language?: NotificationLanguage }): SupportNotification;
  setNotificationActive(id: number, active: boolean): SupportNotification[];
  deleteNotification(id: number): SupportNotification[];
  listGoals(): FundraisingGoal[];
  createGoal(input: { collectedRub: number; goalRub: number; usdRate: number }): FundraisingGoal;
  updateGoal(id: number, patch: { collectedRub?: number; goalRub?: number; usdRate?: number }): FundraisingGoal;
  setGoalActive(id: number): FundraisingGoal[];
  deleteGoal(id: number): FundraisingGoal[];
  getActive(language?: SupportSiteLanguage): SupportConfig;
  getPaymentConfig(): SupportPaymentConfig;
  createDonation(input: { name: string; href: string }): SupportPaymentConfig;
  updateDonation(id: number, patch: { name?: string; href?: string }): SupportPaymentConfig;
  deleteDonation(id: number): SupportPaymentConfig;
  updateBankCard(patch: { number?: string; details?: string }): SupportPaymentConfig;
  setSectionVisible(section: SupportPaymentSection, visible: boolean): SupportPaymentConfig;
  createCrypto(input: { asset: string; network: string; address: string; qr?: SupportQrImage | null }): SupportPaymentConfig;
  updateCrypto(
    id: number,
    patch: { asset?: string; network?: string; address?: string; qr?: SupportQrImage | null }
  ): SupportPaymentConfig;
  deleteCrypto(id: number): SupportPaymentConfig;
  readCryptoQr(id: number): SupportQrImage | null;
}

export function createSupportStore(db: SqliteDatabase): SupportStore {
  db.exec(SUPPORT_SCHEMA);
  migrateNotificationLanguage(db);
  seedPaymentDefaults(db);
  db.exec("PRAGMA foreign_keys = ON");

  function write<T>(operation: () => T): T {
    db.exec("BEGIN IMMEDIATE");
    try {
      const result = operation();
      db.exec("COMMIT");
      return result;
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
  }

  function allNotifications(): SupportNotification[] {
    const rows = db.prepare("SELECT * FROM support_notifications ORDER BY id ASC").all() as Record<string, unknown>[];
    return rows.map(rowNotification);
  }

  function notificationById(id: number): SupportNotification | null {
    const row = db.prepare("SELECT * FROM support_notifications WHERE id = ?").get(id) as
      | Record<string, unknown>
      | undefined;
    return row ? rowNotification(row) : null;
  }

  function allGoals(): FundraisingGoal[] {
    const rows = db.prepare("SELECT * FROM support_fundraising_goals ORDER BY id ASC").all() as Record<string, unknown>[];
    return rows.map(rowGoal);
  }

  function goalById(id: number): FundraisingGoal | null {
    const row = db.prepare("SELECT * FROM support_fundraising_goals WHERE id = ?").get(id) as
      | Record<string, unknown>
      | undefined;
    return row ? rowGoal(row) : null;
  }

  function donationById(id: number): DonationService | null {
    const row = db.prepare("SELECT * FROM support_donation_links WHERE id = ?").get(id) as
      | Record<string, unknown>
      | undefined;
    return row ? rowDonation(row) : null;
  }

  function cryptoById(id: number): CryptoPaymentMethod | null {
    const row = db.prepare("SELECT * FROM support_crypto_methods WHERE id = ?").get(id) as
      | Record<string, unknown>
      | undefined;
    return row ? rowCrypto(row) : null;
  }

  function paymentConfig(): SupportPaymentConfig {
    const donations = (db.prepare("SELECT * FROM support_donation_links ORDER BY sort_order ASC, id ASC").all() as
      Record<string, unknown>[]).map(rowDonation);
    const bankRow = db.prepare("SELECT * FROM support_bank_card WHERE id = 1").get() as
      | Record<string, unknown>
      | undefined;
    const crypto = (db.prepare("SELECT * FROM support_crypto_methods ORDER BY sort_order ASC, id ASC").all() as
      Record<string, unknown>[]).map(rowCrypto);
    return { donations, bank: rowBankCard(bankRow), crypto, sections: rowPaymentSections(db) };
  }

  function nextOrder(table: "support_donation_links" | "support_crypto_methods"): number {
    const row = db.prepare(`SELECT COALESCE(MAX(sort_order), 0) + 1 AS next FROM ${table}`).get() as { next: number };
    return Number(row.next);
  }

  function qrColumns(qr: SupportQrImage | null | undefined): [string | null, Uint8Array | null, string | null] {
    if (!qr) return [null, null, null];
    return [qr.mime, qr.data, qr.revision];
  }

  return {
    listNotifications() {
      return allNotifications();
    },

    createNotification(input) {
      return write(() => {
        const title = normalizeText(input.title, SUPPORT_MAX_TITLE, "title");
        const body = normalizeText(input.body, SUPPORT_MAX_BODY, "body");
        const href = normalizeHref(input.href);
        const level = input.level === undefined ? "info" : validateLevel(input.level);
        const language = input.language === undefined ? "ru" : validateNotificationLanguage(input.language);
        const count = (db.prepare("SELECT COUNT(*) AS n FROM support_notifications").get() as { n: number }).n;
        if (count >= SUPPORT_MAX_NOTIFICATIONS) throw new RangeError("too many notifications");
        const now = Date.now();
        const info = db.prepare(
          "INSERT INTO support_notifications (title, body, href, level, language, is_active, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
        ).run(title, body, href, level, language, 1, now, now);
        return notificationById(Number(info.lastInsertRowid))!;
      });
    },

    updateNotification(id, patch) {
      return write(() => {
        validateId(id);
        const current = notificationById(id);
        if (!current) throw new RangeError("notification not found");
        const title = patch.title === undefined ? current.title : normalizeText(patch.title, SUPPORT_MAX_TITLE, "title");
        const body = patch.body === undefined ? current.body : normalizeText(patch.body, SUPPORT_MAX_BODY, "body");
        const href = patch.href === undefined ? current.href : normalizeHref(patch.href);
        const level = patch.level === undefined ? current.level : validateLevel(patch.level);
        const language = patch.language === undefined ? current.language : validateNotificationLanguage(patch.language);
        db.prepare("UPDATE support_notifications SET title = ?, body = ?, href = ?, level = ?, language = ?, updated_at = ? WHERE id = ?").run(
          title, body, href, level, language, Date.now(), id
        );
        return notificationById(id)!;
      });
    },

    setNotificationActive(id, active) {
      return write(() => {
        validateId(id);
        if (!notificationById(id)) throw new RangeError("notification not found");
        // Unlike the homepage showcase, any number of notifications may stay live;
        // the operator turns each one on and off on its own row.
        db.prepare("UPDATE support_notifications SET is_active = ?, updated_at = ? WHERE id = ?").run(
          active ? 1 : 0, Date.now(), id
        );
        return allNotifications();
      });
    },

    deleteNotification(id) {
      return write(() => {
        validateId(id);
        if (!notificationById(id)) throw new RangeError("notification not found");
        db.prepare("DELETE FROM support_notifications WHERE id = ?").run(id);
        return allNotifications();
      });
    },

    listGoals() {
      return allGoals();
    },

    createGoal(input) {
      return write(() => {
        const goalRub = validateAmount(input.goalRub, "goal");
        if (goalRub <= 0) throw new TypeError("goal must be positive");
        const collectedRub = validateAmount(input.collectedRub ?? 0, "collected");
        const usdRate = validateRate(input.usdRate ?? 1);
        const count = (db.prepare("SELECT COUNT(*) AS n FROM support_fundraising_goals").get() as { n: number }).n;
        const now = Date.now();
        // The first goal goes live immediately; later ones stay as drafts to activate.
        const info = db.prepare(
          "INSERT INTO support_fundraising_goals (collected_rub, goal_rub, usd_rate, is_active, updated_at) VALUES (?, ?, ?, ?, ?)"
        ).run(collectedRub, goalRub, usdRate, count === 0 ? 1 : 0, now);
        return goalById(Number(info.lastInsertRowid))!;
      });
    },

    updateGoal(id, patch) {
      return write(() => {
        validateId(id);
        const current = goalById(id);
        if (!current) throw new RangeError("goal not found");
        const goalRub = patch.goalRub === undefined ? current.goalRub : validateAmount(patch.goalRub, "goal");
        if (goalRub <= 0) throw new TypeError("goal must be positive");
        const collectedRub = patch.collectedRub === undefined ? current.collectedRub : validateAmount(patch.collectedRub, "collected");
        const usdRate = patch.usdRate === undefined ? current.usdRate : validateRate(patch.usdRate);
        db.prepare("UPDATE support_fundraising_goals SET collected_rub = ?, goal_rub = ?, usd_rate = ?, updated_at = ? WHERE id = ?").run(
          collectedRub, goalRub, usdRate, Date.now(), id
        );
        return goalById(id)!;
      });
    },

    setGoalActive(id) {
      return write(() => {
        validateId(id);
        if (!goalById(id)) throw new RangeError("goal not found");
        const now = Date.now();
        db.prepare("UPDATE support_fundraising_goals SET is_active = 0").run();
        db.prepare("UPDATE support_fundraising_goals SET is_active = 1, updated_at = ? WHERE id = ?").run(now, id);
        return allGoals();
      });
    },

    deleteGoal(id) {
      return write(() => {
        validateId(id);
        if (!goalById(id)) throw new RangeError("goal not found");
        db.prepare("DELETE FROM support_fundraising_goals WHERE id = ?").run(id);
        return allGoals();
      });
    },

    getActive(language) {
      const rows = (language
        ? db.prepare("SELECT * FROM support_notifications WHERE is_active = 1 AND (language = ? OR language = 'both') ORDER BY id ASC").all(language)
        : db.prepare("SELECT * FROM support_notifications WHERE is_active = 1 ORDER BY id ASC").all()) as Record<string, unknown>[];
      const goalRow = db.prepare("SELECT * FROM support_fundraising_goals WHERE is_active = 1 ORDER BY id ASC LIMIT 1").get() as
        | Record<string, unknown>
        | undefined;
      return { notifications: rows.map(rowNotification), goal: goalRow ? rowGoal(goalRow) : null };
    },

    getPaymentConfig() {
      return paymentConfig();
    },

    createDonation(input) {
      return write(() => {
        const count = (db.prepare("SELECT COUNT(*) AS n FROM support_donation_links").get() as { n: number }).n;
        if (count >= SUPPORT_MAX_DONATIONS) throw new RangeError("too many donation services");
        const name = normalizeText(input.name, SUPPORT_MAX_DONATION_NAME, "name");
        const href = requiredHref(input.href);
        const now = Date.now();
        db.prepare(
          "INSERT INTO support_donation_links (name, href, sort_order, updated_at) VALUES (?, ?, ?, ?)"
        ).run(name, href, nextOrder("support_donation_links"), now);
        return paymentConfig();
      });
    },

    updateDonation(id, patch) {
      return write(() => {
        validateId(id);
        const current = donationById(id);
        if (!current) throw new RangeError("donation service not found");
        const name = patch.name === undefined ? current.name : normalizeText(patch.name, SUPPORT_MAX_DONATION_NAME, "name");
        const href = patch.href === undefined ? current.href : requiredHref(patch.href);
        db.prepare("UPDATE support_donation_links SET name = ?, href = ?, updated_at = ? WHERE id = ?").run(
          name, href, Date.now(), id
        );
        return paymentConfig();
      });
    },

    deleteDonation(id) {
      return write(() => {
        validateId(id);
        if (!donationById(id)) throw new RangeError("donation service not found");
        db.prepare("DELETE FROM support_donation_links WHERE id = ?").run(id);
        return paymentConfig();
      });
    },

    updateBankCard(patch) {
      return write(() => {
        const current = rowBankCard(db.prepare("SELECT * FROM support_bank_card WHERE id = 1").get() as
          | Record<string, unknown>
          | undefined);
        const number = patch.number === undefined ? current.number : normalizeText(patch.number, SUPPORT_MAX_BANK_NUMBER, "card number");
        const details = patch.details === undefined ? current.details : normalizeText(patch.details, SUPPORT_MAX_BANK_DETAILS, "card details");
        db.prepare(
          `INSERT INTO support_bank_card (id, number, details, updated_at) VALUES (1, ?, ?, ?)
           ON CONFLICT(id) DO UPDATE SET number = excluded.number, details = excluded.details, updated_at = excluded.updated_at`
        ).run(number, details, Date.now());
        return paymentConfig();
      });
    },

    setSectionVisible(section, visible) {
      if (!isSupportPaymentSection(section)) throw new TypeError("invalid section");
      if (typeof visible !== "boolean") throw new TypeError("invalid visibility");
      return write(() => {
        const sections = rowPaymentSections(db);
        sections[section] = visible;
        db.prepare(
          `INSERT INTO support_settings (key, value, updated_at) VALUES (?, ?, ?)
           ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at`
        ).run(PAYMENT_SECTIONS_KEY, JSON.stringify(sections), Date.now());
        return paymentConfig();
      });
    },

    createCrypto(input) {
      return write(() => {
        const count = (db.prepare("SELECT COUNT(*) AS n FROM support_crypto_methods").get() as { n: number }).n;
        if (count >= SUPPORT_MAX_CRYPTO) throw new RangeError("too many crypto methods");
        const asset = normalizeText(input.asset, SUPPORT_MAX_CRYPTO_ASSET, "asset");
        const network = normalizeText(input.network, SUPPORT_MAX_CRYPTO_NETWORK, "network");
        const address = normalizeText(input.address, SUPPORT_MAX_CRYPTO_ADDRESS, "address");
        const [mime, data, revision] = qrColumns(input.qr);
        db.prepare(
          `INSERT INTO support_crypto_methods
             (asset, network, address, qr_src, qr_mime, qr_data, qr_revision, sort_order, updated_at)
           VALUES (?, ?, ?, NULL, ?, ?, ?, ?, ?)`
        ).run(asset, network, address, mime, data, revision, nextOrder("support_crypto_methods"), Date.now());
        return paymentConfig();
      });
    },

    updateCrypto(id, patch) {
      return write(() => {
        validateId(id);
        const current = cryptoById(id);
        if (!current) throw new RangeError("crypto method not found");
        const asset = patch.asset === undefined ? current.asset : normalizeText(patch.asset, SUPPORT_MAX_CRYPTO_ASSET, "asset");
        const network = patch.network === undefined ? current.network : normalizeText(patch.network, SUPPORT_MAX_CRYPTO_NETWORK, "network");
        const address = patch.address === undefined ? current.address : normalizeText(patch.address, SUPPORT_MAX_CRYPTO_ADDRESS, "address");
        if (patch.qr === undefined) {
          db.prepare(
            "UPDATE support_crypto_methods SET asset = ?, network = ?, address = ?, updated_at = ? WHERE id = ?"
          ).run(asset, network, address, Date.now(), id);
        } else if (patch.qr === null) {
          // "Remove QR" removes the fallback path too, not just an uploaded image.
          db.prepare(
            `UPDATE support_crypto_methods
             SET asset = ?, network = ?, address = ?, qr_src = NULL, qr_mime = NULL, qr_data = NULL, qr_revision = NULL, updated_at = ?
             WHERE id = ?`
          ).run(asset, network, address, Date.now(), id);
        } else {
          const [mime, data, revision] = qrColumns(patch.qr);
          db.prepare(
            `UPDATE support_crypto_methods
             SET asset = ?, network = ?, address = ?, qr_mime = ?, qr_data = ?, qr_revision = ?, updated_at = ?
             WHERE id = ?`
          ).run(asset, network, address, mime, data, revision, Date.now(), id);
        }
        return paymentConfig();
      });
    },

    deleteCrypto(id) {
      return write(() => {
        validateId(id);
        if (!cryptoById(id)) throw new RangeError("crypto method not found");
        db.prepare("DELETE FROM support_crypto_methods WHERE id = ?").run(id);
        return paymentConfig();
      });
    },

    readCryptoQr(id) {
      validateId(id);
      const row = db.prepare(
        "SELECT qr_mime, qr_data, qr_revision FROM support_crypto_methods WHERE id = ?"
      ).get(id) as Record<string, unknown> | undefined;
      if (!row || row.qr_data == null || typeof row.qr_mime !== "string" || !row.qr_mime
        || typeof row.qr_revision !== "string" || !row.qr_revision) return null;
      const data = row.qr_data instanceof Uint8Array
        ? row.qr_data
        : new Uint8Array(row.qr_data as ArrayBuffer);
      return { mime: row.qr_mime, data, revision: row.qr_revision };
    },
  };
}

let storePromise: Promise<SupportStore | null> | null = null;
let retryAfter = 0;
let activePath: string | null = null;

export async function getSupportStore(): Promise<SupportStore | null> {
  const targetPath = supportPath();
  if (storePromise && activePath !== targetPath) {
    storePromise = null;
    activePath = null;
    retryAfter = 0;
  }
  if (!storePromise) {
    // Avoid repeating initialization and warnings on every request during an outage.
    if (Date.now() < retryAfter) return null;
    activePath = targetPath;
    storePromise = (async () => {
      let db: SqliteDatabase | null = null;
      try {
        const fs = await import("node:fs");
        const path = await import("node:path");
        fs.mkdirSync(path.dirname(targetPath), { recursive: true });
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        const sqlite = (await import("node:sqlite" as string)) as any;
        db = new sqlite.DatabaseSync(targetPath);
        db.exec("PRAGMA busy_timeout = 5000;");
        return createSupportStore(db);
      } catch (error) {
        try { db?.close(); } catch { /* Preserve the initialization error. */ }
        console.warn("support content unavailable: " + (error as Error).message);
        retryAfter = Date.now() + 5_000;
        storePromise = null;
        return null;
      }
    })();
  }
  return storePromise;
}
