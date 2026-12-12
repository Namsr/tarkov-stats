import assert from "node:assert/strict";
import { readFileSync, realpathSync } from "node:fs";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { NextRequest } from "next/server.js";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ts from "typescript";

const clientModules = ["/lib/i18n/context.tsx", "/components/NotFoundPage.tsx", "/components/LanguageToggle.tsx"];
const requestModule = "data:text/javascript,let state;export const setRequest=(value)=>{state=value};export const headers=async()=>state.headers;export const cookies=async()=>new Map([['lang',{value:state.lang}]])";
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/link" && context.parentURL?.endsWith("/components/NotFoundPage.tsx")) {
      return { shortCircuit: true, url: "data:text/javascript,import {createElement} from 'react'; export default function Link(props){return createElement('a',props)}" };
    }
    if (specifier === "next/navigation" && context.parentURL?.endsWith("/components/LanguageToggle.tsx")) {
      return { shortCircuit: true, url: "data:text/javascript,export const usePathname=()=>'/compare';export const useSearchParams=()=>new URLSearchParams('a=42')" };
    }
    if (specifier === "@/lib/i18n/context") {
      return { shortCircuit: true, url: pathToFileURL(realpathSync(resolve("lib/i18n/context.tsx"))).href };
    }
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "next/headers" && context.parentURL?.endsWith("/lib/i18n/server.ts")) {
      return { shortCircuit: true, url: requestModule };
    }
    if (specifier === "react" && context.parentURL?.startsWith("data:")) return nextResolve(specifier, { ...context, parentURL: import.meta.url });
    return nextResolve(specifier, context);
  },
  load(url, context, nextLoad) {
    if (clientModules.some((name) => url.endsWith(name))) {
      const source = ts.transpileModule(readFileSync(new URL(url), "utf8"), {
        compilerOptions: { module: ts.ModuleKind.ESNext, jsx: ts.JsxEmit.ReactJSX },
      }).outputText;
      return { shortCircuit: true, format: "module", source };
    }
    return nextLoad(url, context);
  },
});

test("404 uses the requested language without a layout and inherits an existing provider", async () => {
  const { default: NotFoundPage } = await import("../components/NotFoundPage.tsx");
  const { LanguageProvider, useI18n } = await import("../lib/i18n/context.tsx");
  const { dict, messagesFor } = await import("../lib/i18n/dictionary.ts");
  for (const lang of ["ru", "en"]) {
    const html = renderToStaticMarkup(createElement(NotFoundPage, { initialLang: lang, messages: messagesFor(lang) }));
    assert.ok(html.includes(dict[lang]["notFound.title"]));
    assert.ok(html.includes(dict[lang]["notFound.description"]));
    assert.ok(html.includes('href="/"'));
  }
  const html = renderToStaticMarkup(createElement(LanguageProvider, { initialLang: "ru", messages: messagesFor("ru") },
    createElement(NotFoundPage, { initialLang: "en", messages: messagesFor("en") })));
  assert.ok(html.includes(dict.ru["notFound.title"]));
  assert.throws(() => renderToStaticMarkup(createElement(function MissingProvider() { useI18n(); return null; })), /LanguageProvider/);
});

test("both language options are document links and only the current locale supplies the messages", async () => {
  const { default: LanguageToggle } = await import("../components/LanguageToggle.tsx");
  const { LanguageProvider } = await import("../lib/i18n/context.tsx");
  const { dict, messagesFor } = await import("../lib/i18n/dictionary.ts");
  for (const lang of ["en", "ru"]) {
    const messages = messagesFor(lang);
    const other = lang === "en" ? "ru" : "en";
    assert.equal(messages["meta.title"], dict[lang]["meta.title"]);
    assert.equal(messages["meta.description"], dict[lang]["meta.description"]);
    assert.ok(!JSON.stringify(messages).includes(dict[other]["meta.title"]));
    const html = renderToStaticMarkup(createElement(LanguageProvider, { initialLang: lang, messages }, createElement(LanguageToggle)));
    assert.ok(html.includes('href="/api/language?lang=en&amp;returnTo=%2Fcompare%3Fa%3D42"'));
    assert.ok(html.includes('href="/api/language?lang=ru&amp;returnTo=%2Fcompare%3Fa%3D42"'));
    assert.match(html, new RegExp(`hrefLang="${lang}" aria-current="true"`, "i"));
  }
});

test("language link persists the locale and redirects only to a local document", async () => {
  const { GET } = await import("../app/api/language/route.ts");
  const host = "tarkov.example";
  const target = "/population/arena?mode=teamfight#arena-filters";
  function request(query, referer) {
    return new NextRequest(`https://${host}/api/language?${new URLSearchParams(query)}`, {
      headers: { host, ...(referer ? { referer } : {}) },
    });
  }

  const result = GET(request({ lang: "ru", returnTo: target }));
  assert.equal(result.status, 303);
  assert.equal(result.headers.get("location"), target);
  assert.equal(result.headers.get("cache-control"), "private, no-store");
  assert.match(result.headers.get("set-cookie"), /^lang=ru; Path=\/;.*SameSite=lax/i);
  assert.equal(GET(request({ lang: "en" }, `https://${host}/compare?a=123`)).headers.get("location"), "/compare?a=123");
  for (const returnTo of ["//evil.example", "/\\evil.example", "/a/..//evil.example", "https://evil.example", "/api/language?lang=en"]) {
    assert.equal(GET(request({ lang: "en", returnTo }, "https://evil.example/path")).headers.get("location"), "/");
  }
  assert.equal(GET(request({ lang: "invalid" })).status, 400);
});

test("public domains supply their language default until the visitor picks a language", async () => {
  const { setRequest } = await import(requestModule);
  const { resolveLang } = await import("../lib/i18n/server.ts");
  for (const [host, accept, lang, expected] of [
    ["tarkovstats.online", "ru-RU", undefined, "en"],
    ["WWW.TARKOVSTATS.RU:443", "en-US", undefined, "ru"],
    ["tarkovstats.online", "en-US", "ru", "ru"],
    ["tarkovstats.ru", "ru-RU", "en", "en"],
    ["localhost", "ru-RU", undefined, "ru"],
  ]) {
    setRequest({ headers: new Headers({ host, "accept-language": accept }), lang });
    assert.equal(await resolveLang(), expected, host);
  }
});

test("Rust language endpoint matches Next cookie and redirect behavior", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { GET } = await import("../app/api/language/route.ts");
  const server = await startRustBackend();
  t.after(() => server.stop());
  // Fetch rewrites Host to the bind address. Use HTTP directly to exercise
  // the actual forwarded authority that Caddy passes to the Rust server.
  const { get: httpGet } = await import("node:http");
  const direct = (path, headers) => new Promise((resolve, reject) => {
    httpGet(server.base + path, { headers }, (response) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", chunk => { body += chunk; });
      response.once("error", reject);
      response.once("end", () => resolve({
        status: response.statusCode,
        headers: new Headers(Object.entries(response.headers).flatMap(([k, v]) =>
          Array.isArray(v) ? v.map(item => [k, item]) : [[k, String(v)]])),
        text: async () => body,
      }));
    }).once("error", reject);
  });
  const paths = [undefined, "/player/regular/42?cmp=123#history", "/a/../leaderboard?filter=1",
    "/stats?empty=#", "/a/%2e%2e//example.invalid", "/%2Fexample.invalid", "//example.invalid",
    "/\\example.invalid", "/\u0009/example.invalid", "/\r\nLocation: https://example.invalid",
    "/foo\u007f", "https://example.invalid", "/api/language/?lang=en", "/a/%2e%2e/api/language",
    "/профиль?fighter=слон#раздел"];
  const host = "tarkov.example:8443";
  const referers = [undefined, "https://tarkov.example:8443/compare?a=42#ignored",
    "https://tarkov.example/compare", "https://tarkov.example:8444/compare",
    "https://tarkov.example:8443@elsewhere.invalid/compare", "ftp://tarkov.example:8443/compare",
    "https://tarkov.example:8443//example.invalid", "https://tarkov.example:8443/api/language",
    "http://tarkov.example:8443/compare", "invalid"];
  const cases = paths.flatMap(returnTo => referers.map(referer => [new URLSearchParams(
    returnTo === undefined ? { lang: "ru" } : { lang: "en", returnTo }), referer]));
  cases.push([new URLSearchParams("lang=en&lang=ru"), undefined], [new URLSearchParams("lang=fr&lang=en"), undefined],
    [new URLSearchParams("lang=%65n"), undefined], [new URLSearchParams("lang="), undefined],
    [new URLSearchParams("returnTo=/foo"), undefined]);
  for (const [query, referer] of cases) {
    const headers = { host, ...(referer ? { referer } : {}) };
    const path = "/api/language?" + query;
    const rust = await direct(path, headers);
    const next = GET(new NextRequest("https://" + host + path, { headers }));
    const context = path + " :: " + referer;
    assert.equal(rust.status, next.status, context);
    for (const key of ["location", "cache-control"]) assert.equal(rust.headers.get(key), next.headers.get(key), context);
    assert.equal(await rust.text(), "");
    function unpack(result) {
      const cookie = result.headers.get("set-cookie");
      if (!cookie) return [];
      const expires = /Expires=([^;]+)/.exec(cookie);
      assert.ok(expires);
      assert.ok(Math.abs(Date.parse(expires[1]) - Date.now() - 31_536_000_000) < 5000);
      return cookie.replace(expires[0], "Expires=one year").split("; ");
    }
    assert.deepEqual(unpack(rust), unpack(next), context);
    if (rust.status === 303) {
      const location = new URL(rust.headers.get("location"), "https://" + host);
      assert.equal(location.host, host);
    }
  }
  for (const [method, status] of [["HEAD",303],["OPTIONS",204],["POST",405]]) {
    const response = await fetch(server.base + "/api/language?lang=en", { method, redirect: "manual" });
    assert.equal(response.status, status);
    assert.equal(await response.text(), "");
  }
  const normalized = await fetch(server.base + "/api/language/?lang=en", { redirect: "manual" });
  assert.equal(normalized.status, 308);
  assert.equal(normalized.headers.get("location"), "/api/language?lang=en");
  assert.equal(normalized.headers.get("set-cookie"), null);
});
