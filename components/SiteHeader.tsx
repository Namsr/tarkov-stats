"use client";

import { useEffect, useRef, useState } from "react";
import Link from "next/link";
import dynamic from "next/dynamic";
import AverageNavButton from "@/components/AverageNavButton";
import AuthButton from "@/components/AuthButton";
import HeaderIcon from "@/components/HeaderIcon";
import { useI18n } from "@/lib/i18n/context";
import { handleActiveLinkClick } from "@/lib/active-link";
import { useUnseenSupportNotifications } from "@/components/SupportHeaderNotice";
import { usePathname, useRouter } from "next/navigation";

const SearchBar = dynamic(() => import("@/components/SearchBar"));

export default function SiteHeader() {
  const { t } = useI18n();
  const pathname = usePathname();
  const router = useRouter();
  const header = useRef<HTMLElement>(null);
  const [searchOpen, setSearchOpen] = useState(false);
  const unseenSupportIds = useUnseenSupportNotifications(pathname);

  function closePanels() {
    header.current?.querySelector<HTMLElement>(":popover-open")?.hidePopover();
  }

  useEffect(closePanels, [pathname]);

  const leaderboard = { href: "/leaderboard", label: t("nav.leaderboard"), icon: "cup" };
  function link(item: { href: string; label: string; icon: string; support?: boolean }, shortcut = false) {
    const active = pathname === item.href || pathname.startsWith(`${item.href}/`);
    return (
      <Link prefetch={false} href={item.href} aria-current={active ? "page" : undefined}
        className="tactical-nav-link"
        onClick={(event) => {
          closePanels();
          handleActiveLinkClick(event, pathname === item.href, router);
        }}
      >
        {!shortcut && <HeaderIcon name={item.icon} />}
        {item.label}
        {item.support && unseenSupportIds.length > 0 && (
          <span className="tactical-nav-link__dot" role="img" aria-label={t("nav.supportUnread")} />
        )}
      </Link>
    );
  }

  return (
    <header className="site-header" ref={header}>
      <div className="site-header__inner">
        <Link prefetch={false} href="/" className="site-mark">
          <span className="site-mark__icon" aria-hidden="true" />
          <span className="site-mark__text"><span>TARKOV</span><span>STATS</span></span>
        </Link>
        <nav className="site-header__nav" aria-label={t("nav.primary")}>
          <button type="button" className="site-header__menu" popoverTarget="header-sections" aria-label={t("nav.sections")}>
            <HeaderIcon name="grid" /><span>{t("nav.sections")}</span><HeaderIcon name="down" />
            {unseenSupportIds.length > 0 && <span className="tactical-nav-link__dot" />}
          </button>
          <div id="header-sections" className="header-panel" popover="auto">
            <section>
              <h2>{t("nav.stats")}</h2>
              <AverageNavButton onNavigate={closePanels} />
              {link(leaderboard)}
              {link({ href: "/population", label: t("nav.population"), icon: "chart" })}
            </section>
            <section>
              <h2>{t("nav.project")}</h2>
              {link({ href: "/community", label: t("nav.community"), icon: "group" })}
              {link({ href: "/about", label: t("nav.about"), icon: "info" })}
              {link({ href: "/support", label: t("nav.support"), icon: "heart", support: true })}
            </section>
          </div>
          <AverageNavButton shortcut />
          {link(leaderboard, true)}
        </nav>
        <div className="site-header__utilities">
          <button type="button" className="header-search" popoverTarget="header-search" aria-label={t("nav.find")}>
            <HeaderIcon name="search" /><span>{t("nav.find")}</span>
          </button>
          <div id="header-search" className="header-panel" popover="auto"
            onToggle={(event) => setSearchOpen(event.newState === "open")}>
            {searchOpen && <SearchBar autoFocus />}
          </div>
          <AuthButton />
        </div>
      </div>
    </header>
  );
}
