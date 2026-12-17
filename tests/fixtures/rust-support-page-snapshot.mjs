import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { seedAccountPageFixture } from "./rust-account-page-snapshot.mjs";

export async function seedSupportPageFixture(t) {
  const snapshot = await seedAccountPageFixture(t);
  try {
    const db = new DatabaseSync(snapshot.env.ADMIN_ANALYTICS_SQLITE_PATH);
    try {
      db.exec(readFileSync("rust/backend/src/donation_payment/edit.sql","utf8"));
      const updated = Date.now();
      db.prepare("INSERT INTO support_settings(key,value,updated_at) VALUES ('payment_seeded','1',?)").run(updated);
      db.prepare("INSERT INTO support_donation_links(id,name,href,sort_order,updated_at) VALUES (9,?,?,0,?)")
        .run("Fixture support channel","https://donate.example.invalid/no-payment",updated);
      db.prepare("INSERT INTO support_bank_card(id,number,details,updated_at) VALUES (1,?,?,?)")
        .run("Fixture only","No real payment information",updated);
    } finally { db.close(); }
    return {
      ...snapshot,
      env:{...snapshot.env,RUST_ACCOUNT_SSR_ENABLED:"false",RUST_SUPPORT_SSR_ENABLED:"true",
        RUST_SUPPORT_GITHUB_URL:"https://github.com/example-fixture/project",
        RUST_SUPPORT_DISCORD_URL:"https://discord.gg/example-fixture",
        AXIS_GOOGLE_SUBS:snapshot.pairs[1].subject},
    };
  } catch (error) {
    await snapshot.close();
    throw error;
  }
}
