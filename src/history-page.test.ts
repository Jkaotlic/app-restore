import { describe, expect, it, vi } from "vitest";
import script from "./history-page.js?raw";
import fixture from "../src-tauri/tests/fixtures/rap/purchase-search.json";

type Item = { adamId: string; name: string; type: string; date: string | null };
type Page = { items: Item[]; next: string | null } | null;
interface Api {
  extractApps(json: unknown): Page;
  nextBody(pageBody: unknown, batchId: string, first?: unknown): { batchId: string; dsids: unknown[]; [k: string]: unknown };
  isSearchUrl(url: string): boolean;
  crawl(
    first: unknown,
    pageBody: unknown,
    fetchPage: (body: unknown) => Promise<unknown>,
    send: (items: Item[], done: boolean, error: string | null) => Promise<unknown>,
    sleep: (ms: number) => Promise<void>,
  ): Promise<void>;
  bannerText(found: number, phase: "wait" | "done" | "error"): string;
  packed(items: Item[]): Item[][];
  reporter(
    send: (items: Item[], done: boolean, error: string | null) => Promise<unknown>,
    show: (text: string) => void,
  ): (items: Item[], done: boolean, error: string | null) => Promise<void>;
  showBanner(doc: unknown, text: string): void;
}

/** Скрипт окна — обычный скрипт страницы: исполняем его на подставном `globalThis` без `location`
 * (крючки fetch/XHR ставятся только на reportaproblem.apple.com). */
function load(): Api {
  const root: Record<string, unknown> = {};
  new Function("globalThis", script)(root);
  return root.__appRestoreHistory as Api;
}

const page = (ids: string[], next: string | null) => ({
  nextBatchId: next,
  purchases: [{ plis: ids.map((id) => ({ adamId: id, lineItemType: "IOSApp", pliDate: "2026-01-01T00:00:00Z", localizedContent: { nameForDisplay: `App ${id}` } })) }],
});

describe("history page script", () => {
  it("does not hook anything outside reportaproblem", () => {
    const root: Record<string, unknown> = { location: { hostname: "example.com" }, fetch: () => undefined };
    const f = root.fetch;
    new Function("globalThis", script)(root);
    expect(root.fetch).toBe(f);
  });

  it("keeps waiting through sign-in responses and forwards the first purchase page", async () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    const fetch = vi.fn()
      .mockResolvedValueOnce(Response.json({ error: "signin" }, { status: 401 }))
      .mockResolvedValueOnce(Response.json({ status: "signin" }))
      .mockResolvedValueOnce(Response.json(page(["1234567"], null)));
    const root = {
      location: { hostname: "reportaproblem.apple.com" }, fetch, document: {},
      addEventListener: () => {}, __TAURI_INTERNALS__: { invoke }, get top() { return this; },
    };
    new Function("globalThis", "setInterval", script)(root, () => {});
    for (let i = 0; i < 3; i++) {
      await root.fetch("/api/purchase/search");
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    expect(invoke.mock.calls[0][1]).toMatchObject({ items: [{ adamId: "1234567" }], done: true, error: null });
    fetch.mockResolvedValueOnce(Response.json(page(["2345678"], null)));
    await root.fetch("/api/purchase/search");
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
    expect(invoke.mock.calls[1][1]).toMatchObject({ items: [{ adamId: "2345678" }], done: true });
    expect(fetch).toHaveBeenCalledTimes(4);
  });

  it("extracts only iPhone apps from the synthetic fixture", () => {
    const api = load();
    expect(api.extractApps(fixture)).toEqual({
      items: [{ adamId: "6000000001", name: "Пример: музыка", type: "IOSApp", date: "2026-04-09T11:34:34.565Z" }],
      next: "Ch0Isynthetic",
    });
  });

  it("treats a response without purchases as a changed API", () => {
    const api = load();
    expect(api.extractApps({ error: "x" })).toBeNull();
    expect(api.extractApps(null)).toBeNull();
    expect(api.extractApps({ purchases: [], nextBatchId: "" })).toEqual({ items: [], next: null });
  });

  it("tolerates odd plis and falls back to pli.title", () => {
    const api = load();
    const json = {
      purchases: [
        null,
        {
          plis: [
            null,
            { lineItemType: "IOSApp" },
            { lineItemType: "IOSApp", adamId: 1234567, localizedContent: null },
            { lineItemType: "IOSApp", adamId: 417281773, title: "Авито", localizedContent: { nameForDisplay: "  " } },
          ],
        },
      ],
    };
    expect(api.extractApps(json)!.items).toEqual([
      { adamId: "1234567", name: "", type: "IOSApp", date: null },
      { adamId: "417281773", name: "Авито", type: "IOSApp", date: null },
    ]);
  });

  it("builds the next request preserving fields and falling back to query.dsids", () => {
    const api = load();
    expect(api.nextBody({ batchId: null, dsids: ["1000000001"], filter: "all" }, "B2")).toEqual({ batchId: "B2", dsids: ["1000000001"], filter: "all" });
    expect(api.nextBody({}, "B2", { query: { dsids: ["1000000002"] } })).toEqual({ batchId: "B2", dsids: ["1000000002"] });
    expect(api.nextBody({}, "B2")).toEqual({ batchId: "B2", dsids: [] });
  });

  it("recognises the search endpoint only", () => {
    const api = load();
    expect(api.isSearchUrl("https://reportaproblem.apple.com/api/purchase/search")).toBe(true);
    expect(api.isSearchUrl("/api/purchase/search?x=1")).toBe(true);
    expect(api.isSearchUrl("/api/purchase/searchx")).toBe(false);
    expect(api.isSearchUrl("/api/other")).toBe(false);
  });

  it("follows nextBatchId and reports done on the last page", async () => {
    const api = load();
    const bodies: unknown[] = [];
    const sent: [string[], boolean, string | null][] = [];
    const pages: Record<string, unknown> = { B2: page(["2000002"], "B3"), B3: page(["3000003"], null) };
    await api.crawl(
      page(["1000001"], "B2"),
      { batchId: null, dsids: ["1"] },
      async (body) => {
        bodies.push(body);
        return pages[(body as { batchId: string }).batchId];
      },
      async (items, done, error) => sent.push([items.map((i) => i.adamId), done, error]),
      async () => undefined,
    );
    expect(bodies).toEqual([{ batchId: "B2", dsids: ["1"] }, { batchId: "B3", dsids: ["1"] }]);
    expect(sent).toEqual([[["1000001"], false, null], [["2000002"], false, null], [["3000003"], true, null]]);
  });

  it("reports api_changed and http errors and stops", async () => {
    const api = load();
    const sent: [number, boolean, string | null][] = [];
    const send = async (items: Item[], done: boolean, error: string | null) => sent.push([items.length, done, error]);
    await api.crawl({ nope: 1 }, {}, async () => ({}), send, async () => undefined);
    await api.crawl(page(["1000001"], "B2"), {}, async () => { throw new Error("401"); }, send, async () => undefined);
    await api.crawl(page(["1000001"], "B2"), {}, async () => ({ bad: true }), send, async () => undefined);
    expect(sent).toEqual([[0, true, "api_changed"], [1, false, null], [0, true, "http"], [1, false, null], [0, true, "api_changed"]]);
  });

  it("stops after 500 pages", async () => {
    const api = load();
    let calls = 0;
    let last: [boolean, string | null] | null = null;
    await api.crawl(page([], "B"), {}, async () => { calls++; return page([], "B"); }, async (_i, done, error) => { last = [done, error]; }, async () => undefined);
    expect(calls).toBe(499);
    expect(last).toEqual([true, null]);
  });

  it("banner asks to scroll while waiting and says done at the end", () => {
    const api = load();
    expect(api.bannerText(0, "wait")).toBe("Войдите и пролистайте список покупок вниз до конца — так подгрузятся все приложения. Найдено: 0");
    expect(api.bannerText(312, "wait")).toBe("Войдите и пролистайте список покупок вниз до конца — так подгрузятся все приложения. Найдено: 312");
    expect(api.bannerText(1222, "done")).toBe("Готово, найдено 1222. Если нужного нет — введите его название в поиск на этой странице, затем закройте окно.");
    expect(api.bannerText(5, "error")).toBe("Дальше история не загрузилась, найдено 5. Возвращаемся в программу…");
  });

  it("packs batches to at most 500 items and clips names", () => {
    const api = load();
    const items = Array.from({ length: 1201 }, (_, i) => ({ adamId: String(1000000 + i), name: i === 0 ? "я".repeat(5000) : "A", type: "IOSApp", date: null }));
    const packs = api.packed(items);
    expect(packs.map((p) => p.length)).toEqual([500, 500, 201]);
    expect(packs[0][0].name.length).toBe(200);
    expect(Object.keys(packs[0][0]).sort()).toEqual(["adamId", "date", "name", "type"]);
    expect(api.packed([])).toEqual([[]]);
  });

  it("reporter sends packs, done only on the last, and counts distinct apps for the banner", async () => {
    const api = load();
    const sent: [number, boolean, string | null][] = [];
    const shown: string[] = [];
    const report = api.reporter(async (items, done, error) => sent.push([items.length, done, error]), (t) => shown.push(t));
    const it = (id: number) => ({ adamId: String(id), name: "A", type: "IOSApp", date: null });
    await report(Array.from({ length: 600 }, (_, i) => it(1000000 + i)), false, null);
    await report([it(1000000), it(2000000)], true, null);
    expect(sent).toEqual([[500, false, null], [100, false, null], [2, true, null]]);
    expect(shown).toEqual([api.bannerText(600, "wait"), api.bannerText(601, "done")]);
    await report([], true, "http");
    expect(shown[2]).toBe(api.bannerText(601, "error"));
  });

  it("shows one banner element and updates its text", () => {
    const api = load();
    const made: Record<string, unknown>[] = [];
    const doc = {
      body: { append: (el: Record<string, unknown>) => (el.isConnected = true) },
      documentElement: {},
      getElementById: (id: string) => made.find((e) => e.id === id && e.isConnected) ?? null,
      createElement: () => {
        const el: Record<string, unknown> = { style: {}, isConnected: false, setAttribute: (k: string, v: string) => (el[k] = v) };
        made.push(el);
        return el;
      },
    };
    api.showBanner(doc, "один");
    api.showBanner(doc, "два");
    expect(made).toHaveLength(1);
    expect(made[0].textContent).toBe("два");
    expect(made[0].role).toBe("status");
    expect((made[0].style as Record<string, string>).position).toBe("fixed");
    expect((made[0].style as Record<string, string>).pointerEvents).toBe("none");
  });

  it("packed strips a trailing lone surrogate at MAX_NAME and caps adamId", () => {
    const api = load();
    const withEmojiAtBoundary = "a".repeat(199) + "😀rest";
    const packs = api.packed([{ adamId: "1".repeat(80), name: withEmojiAtBoundary, type: "IOSApp", date: null }]);
    expect(packs[0][0].name.length).toBe(199);
    expect(() => JSON.parse(JSON.stringify(packs[0][0].name))).not.toThrow();
    expect(packs[0][0].adamId.length).toBe(32);
  });

  it("forces POST with JSON content-type, decodes Uint8Array body, refreshes rotating headers, and retries 503", async () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    const firstHeaders = new Headers({ scnt: "scnt-2", "x-csrf-token": "csrf-2" });
    const p1 = new Response(JSON.stringify({ ...page(["1234567"], "B2"), query: { dsids: ["42"] } }), { status: 200, headers: firstHeaders });
    const p2Fail = new Response("busy", { status: 503 });
    const p2Ok = new Response(JSON.stringify(page(["2345678"], null)), { status: 200 });
    const fetch = vi.fn()
      .mockResolvedValueOnce(p1)
      .mockResolvedValueOnce(p2Fail)
      .mockResolvedValueOnce(p2Ok);
    const root = {
      location: { hostname: "reportaproblem.apple.com" },
      fetch,
      document: {},
      addEventListener: () => {},
      __TAURI_INTERNALS__: { invoke },
      get top() { return this; },
    };
    new Function("globalThis", "setInterval", "setTimeout", script)(root, () => {}, (fn: () => void) => fn());
    const encoded = new TextEncoder().encode(JSON.stringify({ dsids: ["42"], extra: 1 }));
    await (root.fetch as typeof fetch)("/api/purchase/search", { method: "GET", headers: { scnt: "scnt-1" }, body: encoded as unknown as BodyInit });
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));

    expect(fetch).toHaveBeenCalledTimes(3);
    const [, secondInit] = fetch.mock.calls[1] as [string, RequestInit];
    expect(secondInit.method).toBe("POST");
    const h2 = new Headers(secondInit.headers);
    expect(h2.get("content-type")).toBe("application/json");
    expect(h2.get("scnt")).toBe("scnt-2");
    expect(h2.get("x-csrf-token")).toBe("csrf-2");
    expect(JSON.parse(String(secondInit.body))).toEqual({ batchId: "B2", dsids: ["42"], extra: 1 });
    expect(invoke.mock.calls[1][1]).toMatchObject({ items: [{ adamId: "2345678" }], done: true, error: null });
  });

  it("falls back to passive scroll-capture without closing the window when page 2 fails with 403", async () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    const made: Record<string, unknown>[] = [];
    const doc = {
      body: { append: (el: Record<string, unknown>) => (el.isConnected = true) },
      documentElement: {},
      getElementById: (id: string) => made.find((e) => e.id === id && e.isConnected) ?? null,
      createElement: () => {
        const el: Record<string, unknown> = { style: {}, isConnected: false, setAttribute: (k: string, v: string) => (el[k] = v) };
        made.push(el);
        return el;
      },
    };
    const ids14 = Array.from({ length: 14 }, (_, i) => String(1000000 + i));
    const fetch = vi.fn()
      .mockResolvedValueOnce(Response.json(page(ids14, "B2")))
      .mockResolvedValueOnce(new Response("forbidden", { status: 403 }))
      // Manual scroll by Apple page (with batchId in body!)
      .mockResolvedValueOnce(Response.json(page(["2000001"], null)));
    const root = {
      location: { hostname: "reportaproblem.apple.com" },
      fetch,
      document: doc,
      addEventListener: () => {},
      __TAURI_INTERNALS__: { invoke },
      get top() { return this; },
    };
    new Function("globalThis", "setInterval", "setTimeout", script)(root, () => {}, (fn: () => void) => fn());
    await (root.fetch as typeof fetch)("/api/purchase/search", { method: "POST", body: JSON.stringify({ dsids: ["1"] }) });
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));

    // Crucial: page 2 403 must NOT send fatal error:"http" and must send safe detail:"http_403"
    expect(invoke.mock.calls[1][1]).toMatchObject({ items: [], done: false, error: null, detail: "http_403" });
    expect(String(made[0].textContent)).toContain("пролистайте");
    expect(String(made[0].textContent)).toContain("14");

    // Now user scrolls manually -> Apple's own request has batchId:"B2" -> passive capture picks it up!
    await (root.fetch as typeof fetch)("/api/purchase/search", { method: "POST", body: JSON.stringify({ batchId: "B2", dsids: ["1"] }) });
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(3));
    expect(invoke.mock.calls[2][1]).toMatchObject({ items: [{ adamId: "2000001" }], done: true, error: null });
    expect(String(made[0].textContent)).toContain("Готово, найдено 15");
  });

  it("captures manual in-page Apple search after initial crawl finishes", async () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    const fetch = vi.fn()
      .mockResolvedValueOnce(Response.json(page(["1234567"], null)))
      .mockResolvedValueOnce(Response.json(page(["417281773"], null)));
    const root = {
      location: { hostname: "reportaproblem.apple.com" },
      fetch,
      document: {},
      addEventListener: () => {},
      __TAURI_INTERNALS__: { invoke },
      get top() { return this; },
    };
    new Function("globalThis", "setInterval", script)(root, () => {});
    await (root.fetch as typeof fetch)("/api/purchase/search", { method: "POST", body: JSON.stringify({ dsids: ["1"] }) });
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));

    await (root.fetch as typeof fetch)("/api/purchase/search", { method: "POST", body: JSON.stringify({ dsids: ["1"], searchTerm: "авито" }) });
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
    expect(invoke.mock.calls[1][1]).toMatchObject({ items: [{ adamId: "417281773" }], done: true, error: null });
  });
});
