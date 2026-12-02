import { BANK_CARD, CRYPTO_METHODS, DONATION_LINKS } from "./support.ts";

export interface DonationService {
  id: number;
  name: string;
  href: string;
}

export interface BankCardConfig {
  number: string;
  details: string;
}

export interface CryptoPaymentMethod {
  id: number;
  asset: string;
  network: string;
  address: string;
  qrSrc: string | null;
}

/** Public donation details: the services, the bank card and the crypto wallets. */
export interface SupportPaymentConfig {
  donations: DonationService[];
  bank: BankCardConfig;
  crypto: CryptoPaymentMethod[];
}

/** Normalized raster uploaded as a QR image; stored in the support database. */
export interface SupportQrImage {
  mime: string;
  data: Uint8Array;
  revision: string;
}

/** Keep uploads bounded: a phone screenshot is comfortably below this. */
export const SUPPORT_QR_MAX_BYTES = 4 * 1024 * 1024;
export const SUPPORT_QR_MAX_BODY = Math.ceil(SUPPORT_QR_MAX_BYTES / 3) * 4 + 64 * 1024;
export const SUPPORT_QR_INPUT_TYPES = ["image/png", "image/jpeg", "image/webp"] as const;

/**
 * Initial content for a database that has never been edited. Once the store
 * seeds these rows, the database is the source of truth and deleting a default
 * payment method does not bring it back.
 */
export const DEFAULT_SUPPORT_PAYMENT: SupportPaymentConfig = {
  donations: DONATION_LINKS.map((item, index) => ({
    id: index + 1,
    name: item.name,
    href: item.href,
  })),
  bank: { ...BANK_CARD },
  crypto: CRYPTO_METHODS.map((item, index) => ({
    id: index + 1,
    asset: item.asset,
    network: item.network,
    address: item.address,
    qrSrc: item.qrSrc,
  })),
};
