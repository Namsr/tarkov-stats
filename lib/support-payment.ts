import { BANK_CARD, CRYPTO_METHODS, DONATION_LINKS } from "./support.ts";

import type { SupportPaymentConfig } from "./support-payment-contract.ts";
export * from "./support-payment-contract.ts";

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
  sections: { donations: true, bank: true, crypto: true },
};
