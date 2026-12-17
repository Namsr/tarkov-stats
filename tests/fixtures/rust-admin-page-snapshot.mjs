import { seedSupportPageFixture } from "./rust-support-page-snapshot.mjs";

export async function seedAdminPageFixture(t) {
  const snapshot = await seedSupportPageFixture(t);
  return {
    ...snapshot,
    env:{...snapshot.env,RUST_SUPPORT_SSR_ENABLED:"false",RUST_ADMIN_SSR_ENABLED:"true",RUST_ADMIN_BANS_API_ENABLED:"true"},
  };
}
