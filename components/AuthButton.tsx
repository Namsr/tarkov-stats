"use client";

import { useEffect, useState } from "react";
import HeaderIcon from "./HeaderIcon";
import LanguageToggle from "./LanguageToggle";
import ThemeToggle from "./ThemeToggle";
import Link from "next/link";
import { usePathname } from "next/navigation";
import type { SessionUser } from "@/lib/auth/session";
import { useI18n } from "@/lib/i18n/context";

export default function AuthButton() {
  const { t } = useI18n();
  const pathname = usePathname();
  const [user, setUser] = useState<SessionUser | null>(null);
  const [loading, setLoading] = useState(true);
  const [loggingOut, setLoggingOut] = useState(false);
  const [logoutFailed, setLogoutFailed] = useState(false);

  useEffect(() => {
    fetch("/api/auth/me")
      .then((r) => r.json() as Promise<{ user: SessionUser | null }>)
      .then((d) => setUser(d.user))
      .catch(() => {})
      .finally(() => setLoading(false));
  }, []);

  async function logout() {
    setLoggingOut(true);
    setLogoutFailed(false);
    try {
      const response = await fetch("/api/auth/logout", { method: "POST" });
      if (!response.ok) throw new Error(String(response.status));
      window.location.reload();
    } catch {
      setLoggingOut(false);
      setLogoutFailed(true);
    }
  }

  const onProfile = pathname === "/profile";
  const name = user?.name || user?.email || "?";

  return (
    <>
      {!loading && !user && (
        <a href="/api/auth/google" className="tactical-control gap-2" aria-label={t("auth.signIn")}>
          <GoogleIcon /><span>{t("auth.signIn")}</span>
        </a>
      )}
      <button type="button" className="header-account" popoverTarget="header-account"
        aria-label={user ? name + ", " + t("nav.settings") : t("nav.settings")}>
        {user ? (
          <>
            {user.picture ? (
              // eslint-disable-next-line @next/next/no-img-element
              <img src={user.picture} alt="" width={34} height={34} referrerPolicy="no-referrer" />
            ) : <b>{name.charAt(0).toUpperCase()}</b>}
            <HeaderIcon name="down" />
          </>
        ) : <HeaderIcon name="settings" />}
      </button>
      <div id="header-account" className="header-panel" popover="auto">
        {loading && <span className="sr-only" role="status">{t("common.loading")}</span>}
        {user && (
          <Link href={onProfile ? "/" : "/profile"} aria-current={onProfile ? "page" : undefined}>
            <strong className="truncate">{name}</strong>
            <span>{t("nav.profile")}</span>
          </Link>
        )}
        <div>{t("nav.theme")}<ThemeToggle /></div>
        <div>{t("nav.language")}<LanguageToggle /></div>
        {user && (
          <button type="button" onClick={logout} disabled={loggingOut}>
            {loggingOut ? "..." : t("auth.logout")}
          </button>
        )}
        {logoutFailed && <p role="alert">{t("auth.logoutFailed")}</p>}
      </div>
    </>
  );
}

function GoogleIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 48 48" aria-hidden>
      <path
        fill="#FFC107"
        d="M43.6 20.5H42V20H24v8h11.3c-1.6 4.7-6.1 8-11.3 8-6.6 0-12-5.4-12-12s5.4-12 12-12c3.1 0 5.9 1.2 8 3.1l5.7-5.7C34.6 6.1 29.6 4 24 4 12.9 4 4 12.9 4 24s8.9 20 20 20 20-8.9 20-20c0-1.3-.1-2.3-.4-3.5z"
      />
      <path
        fill="#FF3D00"
        d="m6.3 14.7 6.6 4.8C14.7 15.1 18.9 12 24 12c3.1 0 5.9 1.2 8 3.1l5.7-5.7C34.6 6.1 29.6 4 24 4 16.3 4 9.7 8.3 6.3 14.7z"
      />
      <path
        fill="#4CAF50"
        d="M24 44c5.5 0 10.5-2.1 14.3-5.6l-6.6-5.6C29.6 34.6 26.9 36 24 36c-5.2 0-9.6-3.3-11.3-7.9l-6.5 5C9.5 39.6 16.2 44 24 44z"
      />
      <path
        fill="#1976D2"
        d="M43.6 20.5H42V20H24v8h11.3c-.8 2.2-2.2 4.2-4.1 5.6l6.6 5.6C41.4 36.4 44 30.7 44 24c0-1.3-.1-2.3-.4-3.5z"
      />
    </svg>
  );
}
