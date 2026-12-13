import paymentDefaults from "../rust/shared/support-payment-defaults.json" with { type: "json" };

import type { SupportPaymentConfig } from "./support-payment-contract.ts";
export * from "./support-payment-contract.ts";

/**
 * Initial content for a database that has never been edited. Once the store
 * seeds these rows, the database is the source of truth and deleting a default
 * payment method does not bring it back.
 */
export const DEFAULT_SUPPORT_PAYMENT: SupportPaymentConfig = paymentDefaults;
