"use client";

import Link from "next/link";
import SupportContent from "@/components/SupportContent";
import SupportPaymentEditor from "@/components/SupportPaymentEditor";
import { useI18n } from "@/lib/i18n/context";
import type { SupportPaymentConfig } from "@/lib/support-payment-contract";

export default function SupportPage({ isAdmin = false, projectLinks, initialPayment = null }: {
  isAdmin?: boolean;
  projectLinks: { github: string; discord: string };
  initialPayment?: SupportPaymentConfig | null;
}) {
  const { t, lang } = useI18n();

  return (
    <main className="page-frame project-page">
      <header className="project-page__hero">
        <p className="page-kicker">{t("support.kicker")}</p>
        <h1 className="page-title">{t("support.title")}</h1>
        <p className="project-page__lead">{t("support.intro")}</p>
      </header>

      <SupportContent key={lang} />

      <SupportPaymentEditor isAdmin={isAdmin} initialConfig={initialPayment} />

      <section aria-labelledby="support-other">
        <p className="section-kicker">{t("support.otherKicker")}</p>
        <h2 id="support-other" className="section-heading project-section-title">
          {t("support.otherTitle")}
        </h2>
        <p className="project-section-copy">{t("support.otherDescription")}</p>
        <div className="help-grid">
          <a
            className="help-card data-panel"
            href={projectLinks.github}
            target="_blank"
            rel="noopener noreferrer"
          >
            <strong>GitHub</strong>
            <span>{t("support.help.github")}</span>
          </a>
          <a
            className="help-card data-panel"
            href={projectLinks.discord}
            target="_blank"
            rel="noopener noreferrer"
          >
            <strong>Discord</strong>
            <span>{t("support.help.discord")}</span>
          </a>
          <div className="help-card data-panel">
            <strong>{t("support.help.shareTitle")}</strong>
            <span>{t("support.help.share")}</span>
          </div>
          <Link className="help-card data-panel" href="/community">
            <strong>{t("nav.community")}</strong>
            <span>{t("support.help.community")}</span>
          </Link>
        </div>
      </section>
    </main>
  );
}
