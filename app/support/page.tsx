import SupportPage from "@/components/SupportPage";
import { getAdminSession } from "@/lib/admin-auth";

export default async function Page() {
  // The inline editor is rendered only for the single ADMIN_GOOGLE_SUB account.
  // AXIS moderators never reach it, and the write route checks the same subject.
  const admin = await getAdminSession();
  return <SupportPage isAdmin={Boolean(admin)} />;
}
