import SupportPage from "@/components/SupportPage";
import { getAdminSession } from "@/lib/admin-auth";
import { PROJECT_LINKS } from "@/lib/support";
import { DEFAULT_SUPPORT_PAYMENT } from "@/lib/support-payment";

export default async function Page() {
  // The inline editor is rendered only for the single ADMIN_GOOGLE_SUB account.
  // AXIS moderators never reach it, and the write route checks the same subject.
  const admin = await getAdminSession();
  const { github, discord } = PROJECT_LINKS;
  return <SupportPage isAdmin={Boolean(admin)} projectLinks={{ github, discord }} initialPayment={DEFAULT_SUPPORT_PAYMENT} />;
}
