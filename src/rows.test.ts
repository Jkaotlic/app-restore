import { describe, expect, it } from "vitest";
import catalog from "../catalog/ru-removed.json";
import { downloadOnlyNote } from "./versions";
import {
  addLinkRow,
  applyOwnedRow,
  BRAND_FILTERS,
  mergePurchases,
  applyOwned,
  canSelect,
  chipCounts,
  chipList,
  emptySearchText,
  formatPurchasedDate,
  groupPick,
  hasNewer,
  hiddenCount,
  iconFor,
  idleRowsForAutoCheck,
  idsToCheck,
  initialOwned,
  isLight,
  isRawAppId,
  looksLikeLink,
  matchesBrand,
  matchesQuery,
  matchesRow,
  pendingChecks,
  recheckIds,
  rovingIndex,
  selectionLabel,
  selectionSummary,
  sizeText,
  ownedCell,
  phoneCell,
  subLine,
  switchEnToRu,
  rowA11y,
  visibleGroups,
  visibleChecks,
  replacePhoneRows,
  purchasesForSource,
  sourceChoices,
  SOURCE_HINT,
  HIDDEN_PURCHASES_HINT,
  NAMESAKE_NOTE,
  OTHER_ID_LOGIN_NOTE,
  barState,
  dropStoreRows,
  replaceStoreRows,
  storeTerm,
  NO_PHONE_HINT,
  isNewRow,
  retryCatalogErrors,
  showSweepButton,
  needsRelogin,
  sweepText,
} from "./rows";
import type { OwnedEvent, PhoneDto, RowDto } from "./types";
import type { OwnedMap, OwnedState } from "./rows";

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
    min_ios: null,
    ...over,
  };
}
const cat = (id: number, name: string, over: Partial<RowDto> = {}) =>
  row(id, name, { source: "removed", owned: null, removed_from_ru: true, letter: name[0], color: "#21A038", ...over });

const rows: RowDto[] = [
  cat(1, "СберБанк Онлайн"),
  cat(2, "РЖД Пассажирам", { owned: false }),
  cat(3, "Т-Банк", { owned: true }),
  row(10, "Ёлка", { removed_from_ru: true }),
  row(11, "Telegram"),
  row(12, "com.example.copy", { source: "saved", has_saved_copy: true }),
];

const ev = (track_id: number, owned: boolean | null, error: OwnedEvent["error"] = null, over: Partial<OwnedEvent> = {}): OwnedEvent => ({
  track_id,
  owned,
  error,
  available_version: null,
  install_state: "not_installed",
  ...over,
});

const stopErr = { code: "not_logged_in", text: "Вы не вошли в Apple ID. Войдите снова.", retryable: false };
const softErr = { code: "apple_unavailable", text: "Серверы Apple сейчас не отвечают. Попробуйте через 10–15 минут.", retryable: true };

describe("visibleGroups", () => {
  it("purchases, phone, then catalog in clean user-first order", () => {
    const all = [...rows, row(60, "Онлайн", { source: "phone", owned: null })];
    const g = visibleGroups(all, "all", "");
    expect(g.map((x) => [x.key, x.title, x.rows.map((r) => r.track_id)])).toEqual([
      ["buy", "Мои покупки", [10, 11, 12]],
      ["phone", "С этого iPhone", [60]],
      ["catalog", "Удалённые из App Store", [1, 2, 3]],
    ]);
  });
  it("search applies to every group, the catalog too", () => {
    const g = visibleGroups(rows, "all", "  tele ");
    // от трёх букв — ещё и пустая группа «В App Store»
    expect(g.map((x) => x.rows.map((r) => r.track_id))).toEqual([[11], [], [], []]);
  });
  it("link rows join the catalog group", () => {
    const withLink = addLinkRow(rows, row(50, "Новое", { source: "link" }));
    expect(visibleGroups(withLink, "all", "")[2].rows.map((r) => r.track_id)).toEqual([50, 1, 2, 3]);
  });
  it("sections and filters narrow rows accurately", () => {
    const list = [
      cat(1, "Сбер", { category: "bank", owned: null }),
      cat(2, "ВК", { category: "social", owned: true }),
      row(10, "Банк-покупка", { removed_from_ru: true }),
      row(11, "Telegram"),
    ];
    expect(visibleGroups(list, "available", "").map((x) => x.rows.map((r) => r.track_id))).toEqual([[10, 11], [], [2]]);
    expect(visibleGroups(list, "available", "", { onlyRemoved: true }).map((x) => x.rows.map((r) => r.track_id))).toEqual([[10], [], [2]]);
    expect(visibleGroups(list, "removed", "").map((x) => x.rows.map((r) => r.track_id))).toEqual([[10], [], [1, 2]]);
    expect(visibleGroups(list, "available", "сбер").map((x) => x.rows.map((r) => r.track_id))).toEqual([[], [], [1], []]);
  });
});

describe("matchesRow", () => {
  it("finds the exact App Store or bundle ID", () => {
    const row = cat(349863564, "Пример", { bundle_id: "ru.example.My_App" });
    for (const q of ["349863564", "id349863564", "https://apps.apple.com/ru/app/test/id349863564?l=ru", "ru.example.my_app"]) expect(matchesRow(row, q)).toBe(true);
    expect(matchesRow(row, "349863565")).toBe(false);
    expect(matchesRow(cat(0, "Ноль"), "000000")).toBe(false);
    expect(matchesRow(cat(0, "Ноль"), "id000000")).toBe(false);
  });
  it("finds MAX and the historical Купер releases by either spelling", () => {
    const rows = catalog.map((app) => cat(app.track_id, app.name, { aliases: app.aliases }));
    const ids = (query: string) => rows.filter((r) => matchesRow(r, query)).map((r) => r.track_id);
    for (const query of ["Max", "Макс"]) expect(ids(query)).toContain(6739530834);
    for (const query of ["Купер", "Kuper", "СберМаркет"]) {
      expect(ids(query)).toEqual(expect.arrayContaining([1166642457, 6446631659, 6505025679, 6762630283]));
    }
  });

  const sbol = cat(2, "СБОЛ", { aliases: ["Сбер", "СберБанк Онлайн"] });
  it("matches the name or any alias, ignoring case and ё", () => {
    expect(matchesRow(sbol, "сбер")).toBe(true);
    expect(matchesRow(sbol, "БАНК онл")).toBe(true);
    expect(matchesRow(cat(3, "Ёлки", { aliases: ["Новогодние ёлки"] }), "новогодние елки")).toBe(true);
    expect(matchesRow(sbol, "втб")).toBe(false);
    expect(matchesRow(sbol, "   ")).toBe(true);
  });

  // то же правило, что `search_matches` в Rust (спека 2026-11-05-search-by-words + компакт + раскладка)
  it("matches each word separately, hyphen as space, translit, compact words, and EN->RU layout", () => {
    expect(matchesQuery("СберБанк Онлайн", "сбер онлайн")).toBe(true);
    expect(matchesQuery("Тинькофф (Т-Банк)", "т банк")).toBe(true);
    expect(matchesQuery("Тинькофф (Т-Банк)", "т-банк")).toBe(true);
    expect(matchesQuery("Т-Банк: кэшбэк", "тбанк")).toBe(true);
    expect(matchesQuery("Т-Банк: кэшбэк", "tbank")).toBe(true);
    expect(matchesQuery("Альфа-Банк Мобайл Плюс", "альфабанк")).toBe(true);
    expect(matchesQuery("СберБанк Онлайн", "c,th")).toBe(true);
    expect(matchesQuery("Альфа-Банк", "fkmaf")).toBe(true);
    expect(matchesQuery("ВТБ Онлайн", "dn,")).toBe(true);
    expect(switchEnToRu("c,th")).toBe("сбер");
    expect(matchesQuery("Альфа-Банк Мобайл Плюс", "т банк")).toBe(false);
    expect(matchesQuery("Тинькофф (Т-Банк)", "tinkoff")).toBe(true);
    expect(matchesQuery("Telegram Messenger", "телеграм")).toBe(true);
    expect(matchesQuery("Yandex Maps", "яндекс")).toBe(true);
    expect(matchesQuery("СберБанк Онлайн", "банк")).toBe(true);
    expect(matchesQuery("Telegram Messenger", "сбер")).toBe(false);
    expect(matchesQuery("Госуслуги", "-")).toBe(true);
    // буквы вне \p{L} (Other_Alphabetic) — буквы, как `is_alphanumeric` в Rust
    expect(matchesQuery("Госуслуги", "ⓐⓑⓒ")).toBe(false);
  });

  it("matches by bundle_id parts, seller, brand synonyms, and detects links", () => {
    const disguised = row(999, "Toastmas", { aliases: ["Т-Банк (Тинькофф)"], seller: "TBank Dev", disguised: true });
    const byBundle = row(998, "Странное имя", { bundle_id: "ru.sberbank.sberonline" });
    expect(matchesRow(disguised, "tbank dev")).toBe(true);
    expect(matchesRow(disguised, "тбанк")).toBe(true);
    expect(matchesRow(byBundle, "сбер")).toBe(true);
    expect(matchesRow(byBundle, "c,th")).toBe(true);
    expect(matchesBrand(disguised, "tbank")).toBe(true);
    expect(matchesBrand(byBundle, "sber")).toBe(true);
    expect(matchesBrand(disguised, "vtb")).toBe(false);
    expect(BRAND_FILTERS.length).toBeGreaterThanOrEqual(10);
    expect(isRawAppId("417281773")).toBe(true);
    expect(isRawAppId("id417281773")).toBe(true);
    expect(isRawAppId("https://apps.apple.com/ru/app/id417281773")).toBe(false);
    expect(matchesBrand(row(417281773, "PatrolKit", { aliases: ["Авито"] }), "avito")).toBe(true);
    expect(matchesBrand(row(6744154094, "Сила Звука", { aliases: ["СберЗвук"] }), "zvuk")).toBe(true);
    expect(looksLikeLink("https://apps.apple.com/ru/app/id492224193")).toBe(true);
    expect(looksLikeLink("492224193")).toBe(true);
    expect(looksLikeLink("Сбербанк")).toBe(false);
  });
});

describe("chips", () => {
  const list = [
    cat(1, "СберБанк Онлайн", { category: "bank", aliases: ["СБОЛ"] }),
    cat(2, "ВТБ Онлайн", { category: "bank", owned: true, installed_version: "21.3", available_version: "22.1", install_state: "update_available" }),
    cat(3, "ВКонтакте", { category: "social", owned: true, installed_version: "8.90", available_version: "8.90", install_state: "installed" }),
    row(10, "Telegram", { installed_version: "12.1", available_version: null }),
    row(11, "Amperfy", { installed_version: "1.4", available_version: "1.5", install_state: "update_available" }),
    row(12, "copy", { source: "saved" }),
    row(60, "Онлайн", { source: "phone", installed_version: "14.2" }),
    row(70, "Old History", { source: "history" }),
  ];
  it("counts every simplified section accurately", () => {
    const historyIds = new Set([10, 70]);
    expect(chipCounts(list, "", { withPhone: true, historyIds })).toEqual({ available: 7, removed: 3, history: 2, phone: 5, all: 8 });
  });
  it("counts respect the search query", () => {
    expect(chipCounts(list, "сбол", true)).toEqual({ available: 1, removed: 1, history: 0, phone: 0, all: 1 });
    expect(chipCounts(list, "онлайн", true)).toEqual({ available: 3, removed: 2, history: 0, phone: 2, all: 3 });
  });
  it("without a phone «На iPhone» is omitted", () => {
    expect(chipCounts(list, "", false)).toMatchObject({ phone: 0 });
    expect(chipList(false).map((c) => c.key)).toEqual(["available", "removed", "history", "all"]);
    expect(chipList(true).map((c) => c.key)).toEqual(["available", "removed", "history", "phone", "all"]);
  });
});

describe("hasNewer", () => {
  const v = (have: string | null, avail: string | null, install_state: RowDto["install_state"] = "update_available") =>
    row(1, "x", { installed_version: have, available_version: avail, install_state });
  it("only when both versions are known and differ", () => {
    expect(hasNewer(v("21.3", "22.1"))).toBe(true);
    expect(hasNewer(v("2.1", "2.1", "installed"))).toBe(false);
    expect(hasNewer(v(null, "2.1", "not_installed"))).toBe(false);
    expect(hasNewer(v("2.1", null, "installed"))).toBe(false);
    // не сравнить («50800» и «5.8.0»), но разные — показываем
    expect(hasNewer(v("50800", "5.8.0", "unknown"))).toBe(true);
    // на телефоне новее копии — это не «есть новее»
    expect(hasNewer(v("3.0", "2.0", "installed"))).toBe(false);
  });
});

describe("selection summary", () => {
  const MB = 1024 * 1024;
  it("sums known sizes, marks a partial sum with +, omits size when none is known", () => {
    expect(selectionSummary([])).toEqual({ count: 0, size: null });
    expect(selectionSummary([row(1, "a", { size_bytes: 410 * MB }), row(2, "b", { size_bytes: 390 * MB }), row(3, "c", { size_bytes: 350 * MB })])).toEqual({ count: 3, size: "≈ 1,1 ГБ" });
    expect(selectionSummary([row(1, "a", { size_bytes: 410 * MB }), row(2, "b")])).toEqual({ count: 2, size: "≈ 410 МБ+" });
    expect(selectionSummary([row(1, "a"), row(2, "b")])).toEqual({ count: 2, size: null });
    expect(selectionSummary([row(1, "a", { size_bytes: 3 * 1024 * MB })])).toEqual({ count: 1, size: "≈ 3,0 ГБ" });
    expect(selectionSummary([row(1, "a", { size_bytes: 1000 })])).toEqual({ count: 1, size: "≈ 1 МБ" });
  });
  it("one row size for the table: unknown is a dash", () => {
    expect(sizeText(412 * MB)).toBe("412 МБ");
    expect(sizeText(3 * 1024 * MB)).toBe("3,0 ГБ");
    expect(sizeText(null)).toBe("—");
  });
});

describe("hidden selection", () => {
  it("counts chosen rows the section or the search hides", () => {
    const chosen = [cat(1, "Сбер", { category: "bank", owned: true }), row(10, "Telegram"), row(70, "History", { source: "history" })];
    expect(hiddenCount(chosen, "all", "", true)).toBe(0);
    expect(hiddenCount(chosen, "removed", "", true)).toBe(2);
    expect(hiddenCount(chosen, "all", "сбер", true)).toBe(2);
  });
  it("bar label", () => {
    expect(selectionLabel(0, 0)).toBe("Ничего не выбрано");
    expect(selectionLabel(5, 0)).toBe("Выбрано 5");
    expect(selectionLabel(5, 3)).toBe("Выбрано 5 · 3 скрыто фильтром");
  });
});

describe("groupPick", () => {
  it("offers to select every selectable row, then to clear them", () => {
    const list = [row(1, "a"), row(2, "b"), row(3, "c", { ipad_only: true })];
    const ok = (r: RowDto) => !r.ipad_only;
    expect(groupPick(list, ok, new Set([1]))).toEqual({ ids: [1, 2], allOn: false });
    expect(groupPick(list, ok, new Set([1, 2]))).toEqual({ ids: [1, 2], allOn: true });
    expect(groupPick([row(3, "c", { ipad_only: true })], ok, new Set())).toEqual({ ids: [], allOn: false });
  });
  it("skips apps already installed at the same version, keeps ones with a newer version", () => {
    const list = [
      row(1, "стоит", { installed_version: "2.0", available_version: "2.0", install_state: "installed" }),
      row(2, "новее", { installed_version: "1.0", available_version: "2.0", install_state: "update_available" }),
      row(3, "нет", {}),
      row(4, "с телефона", { source: "phone", installed_version: "14.2", install_state: "installed" }),
    ];
    expect(groupPick(list, () => true, new Set())).toEqual({ ids: [2, 3], allOn: false });
    expect(groupPick(list, () => true, new Set([2, 3]))).toEqual({ ids: [2, 3], allOn: true });
  });
});

describe("emptySearchText", () => {
  it("points to the history check", () => {
    expect(emptySearchText(" Сбер ")).toBe("Ничего не нашлось по «Сбер». Попробуйте другое название или проверьте историю покупок.");
  });
});

describe("matchesQuery", () => {
  it("ignores case and ё", () => {
    expect(matchesQuery("Ёлка", "елк")).toBe(true);
    expect(matchesQuery("елка", "ЁЛ")).toBe(true);
    expect(matchesQuery("Telegram", "")).toBe(true);
    expect(matchesQuery("Telegram", "vk")).toBe(false);
  });
});

describe("addLinkRow", () => {
  it("puts a new row on top", () => {
    const r = addLinkRow(rows, row(50, "Новое", { source: "link" }));
    expect(r[0].track_id).toBe(50);
    expect(r).toHaveLength(rows.length + 1);
  });
  it("does not duplicate a row that is already listed", () => {
    const r = addLinkRow(rows, cat(1, "СберБанк Онлайн", { owned: true }));
    expect(r).toHaveLength(rows.length);
    expect(r.find((x) => x.track_id === 1)?.owned).toBe(true);
  });
});

describe("owned states", () => {
  it("initial states come from the rows; unknown catalog rows start idle instead of auto-checking", () => {
    const m = initialOwned(rows);
    expect(m.get(1)).toEqual({ kind: "idle" });
    expect(m.get(2)).toEqual({ kind: "no" });
    expect(m.get(3)).toEqual({ kind: "yes" });
    expect(m.get(11)).toEqual({ kind: "yes" });
  });
  it("only unknown catalog rows are sent to check_owned", () => {
    expect(idsToCheck(rows)).toEqual([1]);
  });
  it("events fill rows one by one", () => {
    let m = initialOwned([cat(1, "А"), cat(2, "Б"), cat(3, "В")]);
    m = applyOwned(m, ev(1, true, null));
    m = applyOwned(m, ev(2, false, null));
    m = applyOwned(m, ev(3, null, softErr));
    expect(m.get(1)).toEqual({ kind: "yes" });
    expect(m.get(2)).toEqual({ kind: "no" });
    expect(m.get(3)).toEqual({ kind: "error", error: softErr });
  });
  it("a stopping error ends the check for every row still waiting", () => {
    let m: OwnedMap = new Map([...initialOwned([cat(1, "А"), cat(2, "Б"), cat(3, "В", { owned: true })]), [1, { kind: "checking" }], [2, { kind: "checking" }]]);
    m = applyOwned(m, ev(1, null, stopErr));
    expect(m.get(1)).toEqual({ kind: "error", error: stopErr });
    expect(m.get(2)).toEqual({ kind: "error", error: stopErr });
    expect(m.get(3)).toEqual({ kind: "yes" });
  });
  // те же коды, что stops_owned_check в Rust: сбой входа/сети и исчерпанные повторы останавливают проход
  it("network, auth, account-action and retry-exhaustion errors stop the check", () => {
    for (const code of ["connection_failed", "apple_auth_rejected", "account_action_required", "apple_unavailable"]) {
      const err = { code, text: "текст", retryable: false };
      let m: OwnedMap = new Map([...initialOwned([cat(1, "А"), cat(2, "Б")]), [1, { kind: "checking" }], [2, { kind: "checking" }]]);
      m = applyOwned(m, ev(1, null, err));
      expect(m.get(1), code).toEqual({ kind: "error", error: err });
      expect(m.get(2), code).toEqual({ kind: "error", error: err });
    }
  });
  it("app_gone is a final answer: not owned, with its own state, others keep idle", () => {
    const gone = { code: "app_gone", text: "Apple больше не отдаёт это приложение для скачивания", retryable: false, ref_code: null };
    let m = initialOwned([cat(1, "А"), cat(2, "Б")]);
    m = applyOwned(m, ev(1, false, gone));
    expect(m.get(1)).toEqual({ kind: "gone" });
    expect(m.get(2)).toEqual({ kind: "idle" });
  });
  it("a non-stopping error leaves others untouched", () => {
    const err = { code: "unknown", text: "текст", retryable: false };
    let m = initialOwned([cat(1, "А"), cat(2, "Б")]);
    m = applyOwned(m, ev(1, null, err));
    expect(m.get(2)).toEqual({ kind: "idle" });
  });
  // обновившиеся с 0.3.5: вход сохранён, но мёртв на новом движке — им один баннер вместо россыпи ошибок
  it("needsRelogin: saved account with a dead login, not a network failure", () => {
    const dead = { code: "not_logged_in", text: "Вы не вошли в Apple ID. Войдите снова.", retryable: false };
    let m = initialOwned([cat(1, "А"), cat(2, "Б")]);
    m = applyOwned(m, ev(1, null, dead));
    expect(needsRelogin("ma***@example.com", null, m)).toBe(true);
    expect(needsRelogin("ma***@example.com", "not_logged_in", initialOwned([cat(1, "А")]))).toBe(true);
    // входа не было сохранено — это не «войти заново», а обычный первый вход
    expect(needsRelogin(null, "not_logged_in", m)).toBe(false);
    // сбой сети — не про вход
    expect(needsRelogin("ma***@example.com", null, applyOwned(initialOwned([cat(1, "А")]), ev(1, null, softErr)))).toBe(false);
    expect(needsRelogin("ma***@example.com", "connection_failed", initialOwned([cat(1, "А")]))).toBe(false);
    // всё в порядке
    expect(needsRelogin("ma***@example.com", null, initialOwned([cat(1, "А")]))).toBe(false);
  });
  it("after purchases arrive checking rows go with pendingChecks", () => {
    const list = [cat(1, "А"), cat(2, "Б", { owned: true }), row(60, "О", { source: "phone", owned: null }), row(61, "Ч", { source: "phone", owned: null, other_account: true }), row(10, "Покупка")];
    let m: OwnedMap = new Map([...initialOwned(list), [1, { kind: "checking" }], [60, { kind: "checking" }]]);
    expect(pendingChecks(list, m)).toEqual([1, 60]);
    m = applyOwned(m, ev(1, true, null));
    expect(pendingChecks(list, m)).toEqual([60]);
  });
  it("recheck sends the row again together with any active checking rows", () => {
    const err = { code: "unknown", text: "текст", retryable: false };
    let m: OwnedMap = new Map([...initialOwned([cat(1, "А"), cat(2, "Б")]), [2, { kind: "checking" }]]);
    m = applyOwned(m, ev(1, null, err));
    expect(recheckIds(m, 1)).toEqual([1, 2]);
  });
  it("idleRowsForAutoCheck checks only small filtered sets up to the limit", () => {
    const few = [cat(1, "Альфа"), cat(2, "Альт", { owned: true }), row(60, "Альбом", { source: "phone", owned: null })];
    expect(idleRowsForAutoCheck(visibleGroups(few, "all", "аль"), initialOwned(few), 6)).toEqual([60, 1]);
    const many = Array.from({ length: 7 }, (_, i) => cat(100 + i, `Банк ${i}`));
    expect(idleRowsForAutoCheck(visibleGroups(many, "all", "банк"), initialOwned(many), 6)).toEqual([]);
  });
});

describe("visibleChecks", () => {
  it("sends Rust only the shown rows actively checking, in screen order", () => {
    const list = [cat(1, "Альфа"), cat(2, "Бета"), cat(3, "Альт", { owned: true }), row(60, "Альбом", { source: "phone", owned: null })];
    const m: OwnedMap = new Map([...initialOwned(list), [1, { kind: "checking" }], [2, { kind: "checking" }], [60, { kind: "checking" }]]);
    expect(visibleChecks(visibleGroups(list, "all", "аль"), m)).toEqual([60, 1]);
    expect(visibleChecks(visibleGroups(list, "all", "бета"), m)).toEqual([2]);
    expect(visibleChecks(visibleGroups(list, "all", "бета"), applyOwned(m, ev(2, true, null)))).toEqual([]);
  });
});

describe("canSelect", () => {
  const yes = { kind: "yes" } as const;
  it("Apple no longer serves it: not selectable", () => {
    expect(canSelect(cat(1, "А"), { kind: "gone" })).toBe(false);
  });
  it("too new for the phone iOS: still selectable", () => {
    expect(canSelect(row(80, "Т-Банк", { min_ios: "17.0", available_version: "7.1" }), yes, true)).toBe(true);
  });
  it("phone rows need a confirmed purchase and the same Apple ID", () => {
    const p = row(60, "О", { source: "phone", owned: null });
    expect(canSelect(p, { kind: "checking" })).toBe(false);
    expect(canSelect(p, { kind: "yes" })).toBe(true);
    expect(canSelect(p, { kind: "no" })).toBe(false);
    expect(canSelect({ ...p, other_account: true }, { kind: "yes" })).toBe(false);
    expect(idsToCheck([p, { ...p, track_id: 61, other_account: true }, { ...p, track_id: 62, owned: true }])).toEqual([60]);
  });
  it("catalog rows need a confirmed purchase or a saved copy", () => {
    expect(canSelect(cat(1, "А"), { kind: "checking" })).toBe(false);
    expect(canSelect(cat(1, "А"), { kind: "yes" })).toBe(true);
    expect(canSelect(cat(1, "А"), { kind: "no" })).toBe(false);
    expect(canSelect(cat(1, "А"), { kind: "error", error: softErr })).toBe(false);
    expect(canSelect(cat(1, "А", { has_saved_copy: true }), { kind: "no" })).toBe(true);
  });
  it("iPad-only rows are disabled when installing to an iPhone, enabled for an iPad or no phone", () => {
    const pad = cat(1, "ВКонтакте для iPad", { ipad_only: true, owned: true });
    expect(canSelect(pad, { kind: "yes" }, true)).toBe(false);
    expect(canSelect(pad, { kind: "yes" }, false)).toBe(true);
    expect(canSelect(row(11, "x", { ipad_only: true }), undefined, true)).toBe(false);
    expect(canSelect(cat(2, "Обычное"), { kind: "yes" }, true)).toBe(true);
  });
  it("purchases, links and saved copies are always selectable", () => {
    expect(canSelect(row(11, "Telegram"), undefined)).toBe(true);
    expect(canSelect(row(12, "x", { source: "saved" }), undefined)).toBe(true);
    expect(canSelect(row(50, "x", { source: "link" }), undefined)).toBe(true);
  });
});

describe("rovingIndex", () => {
  it("arrows move through the chips and wrap, Home and End jump, other keys do nothing", () => {
    expect(rovingIndex("ArrowRight", 0, 7)).toBe(1);
    expect(rovingIndex("ArrowRight", 6, 7)).toBe(0);
    expect(rovingIndex("ArrowLeft", 0, 7)).toBe(6);
    expect(rovingIndex("Home", 4, 7)).toBe(0);
    expect(rovingIndex("End", 1, 7)).toBe(6);
    expect(rovingIndex("Enter", 1, 7)).toBeNull();
    // разделы в боковой панели — столбиком: вниз и вверх
    expect(rovingIndex("ArrowDown", 6, 7)).toBe(0);
    expect(rovingIndex("ArrowUp", 0, 7)).toBe(6);
  });
});

describe("iconFor", () => {
  it("uses the catalog letter and colour", () => {
    expect(iconFor(cat(1, "СберБанк", { letter: "С", color: "#21A038" }))).toEqual({ letter: "С", color: "#21A038" });
  });
  it("derives a stable letter and colour for purchases", () => {
    const a = iconFor(row(11, "telegram"));
    expect(a.letter).toBe("T");
    expect(a.color).toMatch(/^#[0-9A-F]{6}$/i);
    expect(iconFor(row(11, "telegram"))).toEqual(a);
  });
  it("light backgrounds get dark ink", () => {
    expect(isLight("#ffdd2d")).toBe(true);
    expect(isLight("#FFFFFF")).toBe(true);
    expect(isLight("#21A038")).toBe(false);
    expect(isLight("#0a2973")).toBe(false);
    expect(isLight("oops")).toBe(false);
  });
  it("skips non-letters and handles an empty name", () => {
    expect(iconFor(row(11, "«2ГИС»")).letter).toBe("2");
    expect(iconFor(row(11, "")).letter).toBe("?");
  });
});

describe("progressive purchases", () => {
  it("keeps the catalog and link rows on screen and takes the rest from the purchases", () => {
    const now = [row(50, "Ссылка", { source: "link" }), cat(1, "СберБанк Онлайн", { owned: true }), row(12, "copy", { source: "saved" })];
    const incoming = [cat(1, "СберБанк Онлайн"), row(10, "Ёлка"), row(11, "Telegram")];
    const m = mergePurchases(now, incoming);
    // копия 12 не среди покупок — остаётся внизу
    expect(m.map((r) => r.track_id)).toEqual([50, 1, 10, 11, 12]);
    // на экране права уже проверены: строка каталога не откатывается к «Проверяем…»
    expect(m[1].owned).toBe(true);
  });
  it("saved copies that are not among the purchases stay, ones that are get replaced", () => {
    const now = [cat(1, "Сбер"), row(12, "copy", { source: "saved" }), row(13, "copy2", { source: "saved" })];
    const m = mergePurchases(now, [cat(1, "Сбер"), row(13, "Покупка")]);
    expect(m.map((r) => [r.track_id, r.source])).toEqual([[1, "removed"], [13, "purchase"], [12, "saved"]]);
  });
  it("remembered history rows stay unless the purchases list them (hidden ones stay)", () => {
    const now = [cat(1, "Сбер"), row(20, "Скрытое", { source: "history" }), row(21, "Видимое", { source: "history" })];
    const m = mergePurchases(now, [cat(1, "Сбер"), row(21, "Видимое")]);
    expect(m.map((r) => [r.track_id, r.source])).toEqual([[1, "removed"], [21, "purchase"], [20, "history"]]);
  });
  it("a link row that also came as a purchase is not listed twice", () => {
    const m = mergePurchases([row(50, "Ссылка", { source: "link" })], [row(50, "Ссылка"), row(11, "Telegram")]);
    expect(m.map((r) => r.track_id)).toEqual([50, 11]);
  });
});

describe("applyOwnedRow", () => {
  it("brings the version, state and ownership into the row", () => {
    const r = applyOwnedRow([cat(1, "А"), cat(2, "Б")], ev(1, true, null, { available_version: "12.15.0", install_state: "update_available" }));
    expect(r[0]).toMatchObject({ owned: true, available_version: "12.15.0", install_state: "update_available" });
    expect(r[1]).toEqual(cat(2, "Б"));
  });
  it("an error keeps what the row already had", () => {
    const before = cat(1, "А", { owned: true, available_version: "1.0" });
    const r = applyOwnedRow([before], ev(1, null, softErr));
    expect(r[0]).toEqual(before);
  });
});

describe("unknown Apple ID copies", () => {
  it("stay on screen after purchases arrive and can be selected", () => {
    const u = row(5, "com.example.u", { source: "saved", has_saved_copy: true, unknown_account: true });
    const m = mergePurchases([u], [row(1, "Alpha")]);
    expect(m.map((r) => r.track_id)).toEqual([1, 5]);
    expect(canSelect(u, undefined, true)).toBe(true);
  });
});

describe("phone as a source", () => {
  const ph = (udid: string, name: string, target = false): PhoneDto => ({ udid, name, ios_version: "17", device_class: "iPhone", product_type: "p", target });
  it("picker only with more than one phone; target is marked", () => {
    expect(sourceChoices([ph("A", "Новый", true)], "A")).toBeNull();
    expect(sourceChoices([], null)).toBeNull();
    expect(sourceChoices([ph("A", "Новый", true), ph("B", "Старый")], "B")).toEqual([
      { udid: "A", label: "Новый (сюда ставим)", selected: false },
      { udid: "B", label: "Старый", selected: true },
    ]);
  });
  it("new source rows replace only the phone group", () => {
    const list = [row(1, "К", { source: "removed" }), row(60, "Старое", { source: "phone" }), row(10, "П")];
    const next = replacePhoneRows(list, [row(70, "Новое", { source: "phone" })]);
    expect(next.map((r) => r.track_id)).toEqual([1, 10, 70]);
    // строка группы с тем же trackId, что уже есть вне группы, не дублируется
    expect(replacePhoneRows(list, [row(10, "П", { source: "phone" })]).map((r) => r.track_id)).toEqual([1, 10]);
  });
  it("texts", () => {
    expect(SOURCE_HINT).toBe("Само приложение с телефона не забрать — копию скачаем с Apple по номеру. Работает, если приложение есть на Apple ID");
    expect(NAMESAKE_NOTE).toBe("Если у вас было приложение с таким названием, это могло быть другое — удалённое или скрытое");
    expect(HIDDEN_PURCHASES_HINT).toBe("Скрытые покупки: App Store → аватар → ваше имя → Скрытые покупки → Показать");
    expect(OTHER_ID_LOGIN_NOTE).toBe("Войдите в Apple ID, с которого скачано это приложение");
  });
});

describe("purchases built for another source", () => {
  const list = [row(1, "К", { source: "removed" }), row(60, "С нового", { source: "phone" })];
  const incoming = [row(1, "К", { source: "removed" }), row(10, "П"), row(70, "Со старого", { source: "phone" })];
  it("matching tag or no explicit choice: the event is taken as is", () => {
    expect(purchasesForSource(list, incoming, "OLD", null)).toEqual({ rows: incoming, stale: false });
    expect(purchasesForSource(list, incoming, "NEW", "NEW")).toEqual({ rows: incoming, stale: false });
  });
  it("tag differs from the chosen source: phone rows on screen stay, the rest is new", () => {
    const r = purchasesForSource(list, incoming, "OLD", "NEW");
    expect(r.stale).toBe(true);
    expect(r.rows.map((x) => x.track_id)).toEqual([1, 10, 60]);
    // без группы (Lookup упал) — тоже не тот источник: перестроить
    expect(purchasesForSource(list, incoming, null, "NEW").stale).toBe(true);
  });
});

describe("«В App Store»", () => {
  const store = (id: number, name: string, term: string, over: Partial<RowDto> = {}) => row(id, name, { source: "store", owned: null, store_term: term, ...over });

  it("storeTerm: от трёх букв, без пробелов по краям", () => {
    expect(storeTerm("  сб ")).toBeNull();
    expect(storeTerm("")).toBeNull();
    expect(storeTerm(" Сбер ")).toBe("Сбер");
  });

  it("группа есть только при запросе от трёх букв и показывает ответ на этот запрос", () => {
    const list = [cat(1, "Сбербанк"), store(20, "Пример Банк", "сбер"), store(21, "Старое", "почта")];
    expect(visibleGroups(list, "all", "").map((g) => g.key)).toEqual(["buy", "phone", "catalog"]);
    expect(visibleGroups(list, "all", "сб").map((g) => g.key)).toEqual(["buy", "phone", "catalog"]);
    const g = visibleGroups(list, "all", "Сбер ");
    expect(g.map((x) => x.key)).toEqual(["buy", "phone", "catalog", "store"]);
    expect(g[3]).toMatchObject({ title: "В App Store" });
    // имя не совпадает, но это ответ App Store на тот же запрос; ответ на прежний — скрыт
    expect(g[3].rows.map((r) => r.track_id)).toEqual([20]);
    expect(g[0].rows).toEqual([]);
    expect(hiddenCount([list[2]], "all", "сбер", false)).toBe(1);
    expect(chipCounts(list, "сбер", false).all).toBe(2);
    expect(visibleGroups(list, "removed", "сбер")[3].rows).toEqual([]);
  });

  it("replaceStoreRows: новый ответ вместо прежнего, выбранные остаются, повторы со строками экрана — нет", () => {
    const cur = [cat(1, "Сбер"), row(2, "Покупка"), store(20, "Выбрана", "сбер"), store(21, "Не выбрана", "сбер")];
    const incoming = [row(1, "Сбер", { source: "store" }), row(2, "x", { source: "store" }), row(30, "Новая", { source: "store" }), row(20, "Выбрана", { source: "store" })];
    const got = replaceStoreRows(cur, incoming, new Set([20]), "почта");
    expect(got.map((r) => [r.track_id, r.store_term ?? null])).toEqual([[1, null], [2, null], [20, "сбер"], [30, "почта"]]);
    expect(dropStoreRows(got, new Set([20])).map((r) => r.track_id)).toEqual([1, 2, 20]);
  });

  it("покупки не стирают строки App Store, а свои строки берут вместо них", () => {
    const cur = [store(20, "A", "сбер"), store(21, "B", "сбер")];
    expect(mergePurchases(cur, [row(21, "B")]).map((r) => [r.track_id, r.source])).toEqual([[21, "purchase"], [20, "store"]]);
  });

  it("права проверяются, выбрать можно только купленное, сама не отмечается", () => {
    const s = store(20, "A", "сбер");
    expect(idsToCheck([s])).toEqual([20]);
    expect(pendingChecks([s], new Map([[20, { kind: "checking" }]]))).toEqual([20]);
    expect(canSelect(s, { kind: "checking" })).toBe(false);
    expect(canSelect(s, { kind: "no" })).toBe(false);
    expect(canSelect(s, { kind: "yes" })).toBe(true);
  });
});

describe("barState", () => {
  it("ничего не выбрано: обе кнопки неактивны", () => {
    expect(barState(0, true)).toEqual({ go: { text: "Вернуть", disabled: true }, only: { text: "Только скачать", disabled: true }, hint: null });
  });
  it("с телефоном активны обе", () => {
    expect(barState(3, true)).toEqual({ go: { text: "Вернуть 3", disabled: false }, only: { text: "Только скачать 3", disabled: false }, hint: null });
  });
  it("без телефона «Вернуть» неактивна с подсказкой, «Только скачать» — активна", () => {
    expect(barState(2, false)).toEqual({ go: { text: "Вернуть 2", disabled: true }, only: { text: "Только скачать 2", disabled: false }, hint: NO_PHONE_HINT });
  });
  it("ставим на iPhone: «Вернуть N на iPhone»", () => {
    expect(barState(3, true, true).go.text).toBe("Вернуть 3 на iPhone");
    expect(barState(0, true, true).go.text).toBe("Вернуть");
  });
});

describe("«Проверить весь каталог» и «Новое»", () => {
  it("sweep text and button", () => {
    expect(sweepText(null)).toBeNull();
    expect(sweepText({ checked: 3, total: 10, running: true })).toBe("Проверено 3 из 10");
    expect(sweepText({ checked: 0, total: 0, running: true })).toBe("Проверяем…");
    expect(sweepText({ checked: 10, total: 10, running: false })).toBe("Весь каталог проверен");
    expect(sweepText({ checked: 4, total: 10, running: false })).toBe("Проверено 4 из 10");
    expect(showSweepButton(null, true)).toBe(true);
    expect(showSweepButton(null, false)).toBe(false);
    expect(showSweepButton({ checked: 3, total: 10, running: true }, true)).toBe(false);
    expect(showSweepButton({ checked: 4, total: 10, running: false }, true)).toBe(true);
    expect(showSweepButton({ checked: 10, total: 10, running: false }, true)).toBe(false);
  });

  it("«Новое» only on catalog rows signalled by Rust", () => {
    const ids = new Set([5, 6]);
    expect(isNewRow(row(5, "А", { source: "removed" }), ids)).toBe(true);
    expect(isNewRow(row(6, "Б", { source: "purchase" }), ids)).toBe(false);
    expect(isNewRow(row(7, "В", { source: "removed" }), ids)).toBe(false);
  });

  it("sweep retries failed catalog rows only", () => {
    const error = { kind: "error" as const, error: { code: "unknown", text: "x", retryable: true } };
    const all = [row(1, "А", { source: "removed" }), row(2, "Б", { source: "removed" }), row(3, "В", { source: "store" }), row(4, "Г", { source: "removed" })];
    const before: OwnedMap = new Map<number, OwnedState>([
      [1, error],
      [2, { kind: "no" as const }],
      [3, error],
    ]);
    const after = retryCatalogErrors(all, before);
    expect(after.get(1)).toEqual({ kind: "checking" });
    expect(after.get(2)).toEqual({ kind: "no" });
    expect(after.get(3)).toEqual(error);
    expect(after.has(4)).toBe(false);
    expect(before.get(1)).toEqual(error);
  });
});

describe("row cells", () => {
  const no: OwnedState = { kind: "no" };
  it("ownedCell: rules in order", () => {
    expect(ownedCell(row(1, "A", { ipad_only: true }), undefined, true)).toEqual({ text: "только для iPad", tone: "warn" });
    expect(ownedCell(row(1, "A", { other_account: true, purchaser_masked: "ma***@example.com" }), undefined, false)).toEqual({ text: "Куплено на другом Apple ID (ma***@example.com)", tone: "warn" });
    expect(ownedCell(row(1, "A", { other_account: true }), undefined, false)).toEqual({ text: "Куплено на другом Apple ID", tone: "warn" });
    const c = cat(1, "Сбер");
    expect(ownedCell(c, undefined, false)).toEqual({ text: "Проверить", tone: "idle" });
    expect(ownedCell(c, { kind: "idle" }, false)).toEqual({ text: "Проверить", tone: "idle" });
    expect(ownedCell(c, { kind: "checking" }, false)).toEqual({ text: "Проверяем…", tone: "checking" });
    expect(ownedCell(c, { kind: "gone" }, false)).toEqual({ text: "Apple больше не отдаёт", tone: "muted" });
    expect(ownedCell(c, no, false)).toEqual({ text: "Нет на вашем Apple ID", tone: "muted" });
    expect(ownedCell(c, { kind: "error", error: softErr }, false)).toEqual({ text: "Не удалось проверить · повторить", tone: "retry" });
    expect(ownedCell(c, { kind: "yes" }, false)).toEqual({ text: "Куплено", tone: "ok" });
    expect(ownedCell(cat(1, "Сбер", { has_saved_copy: true }), no, false)).toEqual({ text: "Есть копия на компьютере", tone: "plain" });
    expect(ownedCell(row(1, "A", { source: "saved", has_saved_copy: true, unknown_account: true }), undefined, false)).toEqual({ text: "Неизвестный Apple ID", tone: "muted" });
    expect(ownedCell(row(1, "A", { source: "saved" }), undefined, false)).toEqual({ text: "", tone: "muted" });
    expect(ownedCell(cat(1, "A", { other_account: true }), { kind: "checking" }, false).text).toBe("Куплено на другом Apple ID");
    expect(ownedCell(row(1, "A", { ipad_only: true }), undefined, false).text).toBe("Куплено");
    expect(ownedCell(row(1, "A"), undefined, false)).toEqual({ text: "Куплено", tone: "ok" });
    expect(ownedCell(row(1, "A", { source: "link" }), { kind: "yes" }, false)).toEqual({ text: "Куплено", tone: "ok" });
    expect(ownedCell(row(1, "A", { source: "link" }), no, false)).toEqual({ text: "добавлено по ссылке", tone: "muted" });
  });
  it("phoneCell", () => {
    expect(phoneCell(row(1, "A", { installed_version: "1" }), false)).toEqual({ have: "—", newer: null });
    expect(phoneCell(row(1, "A", { installed_version: "21.3", available_version: "22.1" }), true)).toEqual({ have: "21.3", newer: "22.1" });
    expect(phoneCell(row(1, "A", { installed_version: "" }), true)).toEqual({ have: "есть", newer: null });
    expect(phoneCell(row(1, "A", { offloaded: true, available_version: "22.1" }), true)).toEqual({ have: "сгружено ☁️", newer: null });
    expect(phoneCell(row(1, "A"), true)).toEqual({ have: "не установлено", newer: null });
  });
  it("phone chip includes offloaded apps and onlyOffloaded filters to them", () => {
    const installed = row(1, "InstalledApp", { installed_version: "1.0", available_version: "2.0" });
    const offloaded = row(2, "CloudApp", { offloaded: true, installed_version: null, available_version: "3.0" });
    const absent = row(3, "NotHere");
    const list = [installed, offloaded, absent];
    expect(hasNewer(offloaded)).toBe(false);
    expect(chipCounts(list, "", true).phone).toBe(2);
    expect(visibleGroups(list, "phone", "", { withPhone: true }).flatMap((g) => g.rows).map((r) => r.track_id)).toEqual([1, 2]);
    expect(visibleGroups(list, "phone", "", { withPhone: true, onlyOffloaded: true }).flatMap((g) => g.rows).map((r) => r.track_id)).toEqual([2]);
  });
  it("phoneCell: equal versions are not newer", () => {
    expect(phoneCell(row(1, "A", { installed_version: "2.0", available_version: "2.0" }), true)).toEqual({ have: "2.0", newer: null });
  });
  it("subLine: available suffix and precedence", () => {
    const o = {};
    expect(subLine(cat(1, "A", { available_version: "16.2" }), undefined, false, o).text).toBe("удалено из российского App Store · доступно 16.2");
    expect(subLine(row(1, "A", { available_version: "3.0", installed_version: "2.0" }), undefined, false, o).text).toBe("в ваших покупках");
    expect(subLine(row(1, "A", { source: "store", available_version: "12.1" }), undefined, false, o).text).toBe("доступно 12.1");
    const old = row(1, "A", { min_ios: "17.0" });
    expect(subLine(old, undefined, true, { phoneIos: "15.0", chosen: { id: "1", display: null } }).tone).toBe("plain");
    expect(subLine(old, undefined, false, { phoneIos: "15.0" }).tone).toBe("muted");
  });
  it("subLine", () => {
    const o = {};
    expect(subLine(row(1, "A"), undefined, false, { chosen: { id: "1", display: "12.15.0" } })).toEqual({ text: "версия 12.15.0 (выбрана)", tone: "plain" });
    expect(subLine(row(1, "A"), undefined, false, { chosen: { id: "1", display: null } })).toEqual({ text: "выбрана другая версия", tone: "plain" });
    expect(subLine(row(1, "A", { min_ios: "17.0" }), undefined, true, { phoneIos: "15.0" })).toEqual({
      text: "Нужна iOS 17.0, на iPhone 15.0",
      tone: "warn",
      note: downloadOnlyNote("15.0"),
    });
    expect(subLine(cat(1, "A"), undefined, false, o)).toEqual({ text: "удалено из российского App Store", tone: "muted" });
    expect(subLine(row(1, "A", { removed_from_ru: true }), undefined, false, o).text).toBe("удалено из App Store");
    expect(subLine(row(1, "A"), undefined, false, o).text).toBe("в ваших покупках");
    expect(subLine(cat(1, "Toastmas", { aliases: ["Т-Банк (Тинькофф)"], disguised: true, purchased_at: "2024-04-14" }), undefined, false, o).text).toBe("Т-Банк (Тинькофф) · удалено из российского App Store · скачано 14.04.2024");
    expect(formatPurchasedDate("2024-04-14")).toBe("скачано 14.04.2024");
    expect(subLine(row(1, "A", { source: "phone", version: "5.1" }), undefined, false, o).text).toBe("с телефона 5.1");
    expect(subLine(row(1, "A", { source: "phone" }), undefined, false, o).text).toBe("с этого iPhone");
    expect(subLine(row(1, "A", { source: "store", available_version: "12.1" }), { kind: "yes" }, false, o).text).toBe("доступно 12.1");
    expect(subLine(row(1, "A", { source: "store" }), { kind: "yes" }, false, o)).toEqual({ text: "в App Store", tone: "muted" });
    expect(subLine(row(1, "A", { source: "store" }), no, false, o)).toEqual({ text: "в App Store", tone: "muted", note: NAMESAKE_NOTE });
    expect(subLine(row(1, "A", { source: "history" }), undefined, false, o).text).toBe("из истории покупок");
    expect(subLine(row(1, "A", { source: "saved" }), undefined, false, o).text).toBe("копия на компьютере");
    expect(subLine(row(1, "A", { source: "link" }), undefined, false, o).text).toBe("добавлено по ссылке");
  });
  it("rowA11y", () => {
    expect(rowA11y("Сбер", { text: "x", tone: "retry" }, true, false)).toEqual({ pressed: null, disabled: false, label: null });
    expect(rowA11y("Сбер", { text: "Нет на вашем Apple ID", tone: "muted" }, false, false)).toEqual({ pressed: "false", disabled: true, label: "Сбер, не выбрать: Нет на вашем Apple ID" });
    expect(rowA11y("Сбер", { text: "Куплено", tone: "ok" }, true, true)).toEqual({ pressed: "true", disabled: false, label: null });
  });
});
