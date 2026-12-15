import { describe, expect, it } from "vitest";
import { HISTORY_HINT, HISTORY_STEPS, historyProgressText, historyResultText, mergeHistoryRows, rememberHistory, takeHistory, keptHistory, type KeptHistory } from "./history";
import * as history from "./history";
import { dropStoreRows, matchesRow, canSelect, idsToCheck, mergePurchases, pendingChecks, ownedCell, visibleGroups, initialOwned } from "./rows";
import type { HistoryOutcome, RowDto } from "./types";

function row(id: number, name: string, over: Partial<RowDto> = {}): RowDto {
  return {
    track_id: id,
    bundle_id: "",
    name,
    version: "",
    removed_from_ru: false,
    has_saved_copy: false,
    owned: true,
    source: "purchase",
    min_ios: null,
    letter: null,
    color: null,
    installed_version: null,
    available_version: null,
    install_state: "not_installed",
    ipad_only: false,
    unknown_account: false,
    aliases: [],
    category: null,
    size_bytes: null,
    other_account: false,
    purchaser_masked: null,
    ...over,
  };
}
const hist = (id: number, name: string, over: Partial<RowDto> = {}) => row(id, name, { source: "history", owned: null, ...over });
const outcome = (account: string | null, rows: RowDto[], epoch = 7): HistoryOutcome => ({ account, epoch, rows, found: rows.length, error: null });

describe("history group", () => {
  it("appears after purchases only when there are history rows", () => {
    expect(visibleGroups([row(10, "A")], "all", "").map((g) => g.key)).toEqual(["buy", "phone", "catalog"]);
    const g = visibleGroups([row(10, "A"), hist(20, "Сила")], "all", "");
    expect(g.map((x) => [x.key, x.title, x.rows.map((r) => r.track_id)])).toEqual([
      ["buy", "Мои покупки", [10]],
      ["history", "Из истории покупок", [20]],
      ["phone", "С этого iPhone", []],
      ["catalog", "Удалённые из App Store", []],
    ]);
    expect(visibleGroups([hist(20, "Сила")], "all", "сила").map((x) => x.key)).toEqual(["buy", "history", "phone", "catalog", "store"]);
  });

  it("rows are immediately selectable without waiting for check_owned unless declined", () => {
    const r = hist(20, "Сила");
    expect(idsToCheck([r])).toEqual([]);
    expect(pendingChecks([r], initialOwned([r]))).toEqual([]);
    expect(canSelect(r, initialOwned([r]).get(20))).toBe(true);
    expect(canSelect(r, { kind: "no" })).toBe(false);
    expect(canSelect(r, { kind: "gone" })).toBe(false);
    expect(ownedCell(r, initialOwned([r]).get(20), false)).toEqual({ text: "В истории Apple ID", tone: "ok" });
    expect(ownedCell(r, { kind: "no" }, false).text).toBe("Нет на вашем Apple ID");
  });

  it("survive a later purchases load unless purchases now have them", () => {
    const merged = mergePurchases([hist(20, "Сила"), hist(21, "Б")], [row(21, "Б")]);
    expect(merged.map((r) => [r.track_id, r.source])).toEqual([[21, "purchase"], [20, "history"]]);
  });

  it("keeps the historical name searchable when purchases supply a new name", () => {
    const saved = [hist(555555, "Прежнее имя")];
    const rows = mergeHistoryRows(mergePurchases(saved, [row(555555, "Новое имя")]), saved);
    expect(rows).toHaveLength(1);
    expect(["прежнее", "новое", "555555"].every((q) => matchesRow(rows[0], q))).toBe(true);
  });

  it("retains a cached result after clearing an App Store query", () => {
    const saved = hist(555555, "Из истории");
    const hit = row(555555, "Из магазина", {
      source: "store",
      bundle_id: "ru.example.app",
      installed_version: "1.2",
      available_version: "2.0",
      size_bytes: 1234,
      min_ios: "15.0",
      ipad_only: true,
      aliases: ["StoreAlias"],
    });
    const rows = dropStoreRows(mergeHistoryRows([hit], [saved]), new Set());
    expect(rows).toHaveLength(1);
    expect(["истории", "магазина", "ru.example.app", "storealias"].every((q) => matchesRow(rows[0], q))).toBe(true);
    expect(rows[0]).toMatchObject({
      installed_version: "1.2",
      available_version: "2.0",
      size_bytes: 1234,
      min_ios: "15.0",
      ipad_only: true,
    });
    expect(rows[0].aliases).not.toContain("Из истории");
  });

  it("does not pollute aliases with placeholder names", () => {
    const existing = row(777777, "Реальное имя", { aliases: ["Алиас"] });
    const placeholder = hist(777777, "Приложение 777777");
    const merged = mergeHistoryRows([existing], [placeholder]);
    expect(merged[0].aliases).toEqual(["Алиас"]);
  });

  it("adds only rows that are not on screen yet and preserves date/removed metadata", () => {
    const merged = mergeHistoryRows(
      [row(10, "A"), hist(20, "Сила")],
      [hist(10, "A", { purchased_at: "2024-04-14", removed_from_ru: true, seller: "Bank LLC", disguised: true }), hist(20, "Сила"), hist(30, "Новое")],
    );
    expect(merged.map((r) => r.track_id)).toEqual([10, 20, 30]);
    expect(merged[0]).toMatchObject({ purchased_at: "2024-04-14", removed_from_ru: true, seller: "Bank LLC", disguised: true });
  });
});

describe("history kept in app state", () => {
  it("stores an A outcome under A even when it is delivered after the switch to B", () => {
    let kept: KeptHistory = null;
    expect(() => {
      kept = history.rememberHistory(kept, outcome("a@example.com", [hist(20, "A history")], 3));
    }).not.toThrow();
    expect(keptHistory(kept, "a@example.com").map((r) => r.track_id)).toEqual([20]);
    expect(keptHistory(kept, "b@example.com")).toEqual([]);
  });

  it("survives screen changes for the same Apple ID and is dropped for another", () => {
    let h = rememberHistory(null, outcome("a@example.com", [hist(20, "Сила")]));
    h = rememberHistory(h, outcome("a@example.com", [hist(20, "Сила"), hist(30, "Б")]));
    expect(keptHistory(h, "a@example.com").map((r) => r.track_id)).toEqual([20, 30]);
    expect(keptHistory(h, "b@example.com")).toEqual([]);
    expect(keptHistory(h, null)).toEqual([]);
    expect(keptHistory(null, "a@example.com")).toEqual([]);
    // итог пришёл уже для другого Apple ID — прежние строки не смешиваются
    h = rememberHistory(h, outcome("b@example.com", [hist(40, "В")]));
    expect(keptHistory(h, "b@example.com").map((r) => r.track_id)).toEqual([40]);
  });
});

describe("deferred history on the active choose", () => {
  it("ignores A rows after B is current and accepts them only for A", () => {
    const rows = [row(10, "B purchase")];
    const owned = initialOwned(rows);
    const incoming = outcome("a@example.com", [hist(20, "A history")], 3);
    const take = history.takeHistoryForAccount;
    expect(take).toBeTypeOf("function");

    const stale = take?.(rows, owned, incoming, "b@example.com");
    expect(stale).toBeNull();
    expect(rows.map((r) => r.track_id)).toEqual([10]);

    const current = take?.(rows, owned, incoming, " A@Example.com ");
    expect(current?.rows.map((r) => r.track_id)).toEqual([10, 20]);
    expect(current?.added.map((r) => r.track_id)).toEqual([20]);
  });
});

describe("takeHistory", () => {
  it("counts only rows really added and returns null check for history rows", () => {
    const rows = [row(10, "A"), hist(20, "Сила")];
    const owned = initialOwned(rows);
    const same = takeHistory(rows, owned, [hist(20, "Сила")]);
    expect(same.added.map((r) => r.track_id)).toEqual([]);
    expect(same.check).toBeNull();
    const fresh = takeHistory(rows, owned, [hist(40, "В")]);
    expect(fresh.rows.map((r) => r.track_id)).toEqual([10, 20, 40]);
    expect(fresh.added.map((r) => r.track_id)).toEqual([40]);
    expect(fresh.owned.get(40)).toEqual({ kind: "yes" });
    expect(fresh.check).toBeNull();
  });
});

describe("history texts", () => {
  it("progress uses Russian plurals", () => {
    expect(historyProgressText(0)).toBe("Окно Apple открыто — войдите своим Apple ID…");
    expect(historyProgressText(1)).toBe("Найдено 1 приложение…");
    expect(historyProgressText(3)).toBe("Найдено 3 приложения…");
    expect(historyProgressText(11)).toBe("Найдено 11 приложений…");
    expect(historyProgressText(21)).toBe("Найдено 21 приложение…");
    expect(historyProgressText(125)).toBe("Найдено 125 приложений…");
  });

  it("result says how many are new", () => {
    expect(historyResultText(10, 0)).toBe("Готово: в истории 10 приложений — все уже есть в списке");
    // группа стоит выше блока «Не нашли приложение?»: место не называем, к ней ведёт «Показать»
    expect(historyResultText(10, 2)).toBe("Готово: в истории 10 приложений, новых 2 — в группе «Из истории покупок»");
    expect(historyResultText(1222, 433)).toBe("Готово: в истории 1222 приложения, новых 433 — в группе «Из истории покупок»");
    expect(historyResultText(0, 0)).toBe("Готово: в истории покупок приложений для iPhone не нашлось");
  });

  it("three steps before the Apple window opens, in order", () => {
    expect(HISTORY_STEPS).toEqual([
      "Войдите своим Apple ID на странице Apple",
      "Пролистайте список покупок вниз до самого конца — так Apple подгружает все приложения",
      "Когда появится «Готово», закройте окно Apple. Найденное сохранится и появится в поиске",
    ]);
  });

  it("hint", () => {
    expect(HISTORY_HINT).toBe("Приложения из истории этого Apple ID готовы к восстановлению.");
  });
});
