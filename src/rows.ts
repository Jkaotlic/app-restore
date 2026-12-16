// Строки экрана «Выбор»: группы, поиск, проверка покупок. Чистые функции, без DOM.
import type { OwnedEvent, PhoneDto, RowDto, RowSource, SweepDto, UiError } from "./types";
import { downloadOnlyNote, tooOldNote, type ChosenVersion } from "./versions";

/** `idle` — ещё не проверяли; `gone` — Apple больше не отдаёт приложение (`app_gone`). */
export type OwnedState =
  | { kind: "idle" }
  | { kind: "checking" }
  | { kind: "yes" }
  | { kind: "no" }
  | { kind: "gone" }
  | { kind: "error"; error: UiError };
export type OwnedMap = Map<number, OwnedState>;

/** После этих ошибок Rust прекращает `check_owned` (см. `stops_owned_check`):
 * вход мёртв, аккаунт закрыт, Apple сменил вход, нет сети, Apple не отвечает на вход,
 * аккаунт требует действия, повторы 429/5xx исчерпаны. */
const STOPS_CHECK = new Set([
  "not_logged_in", "account_disabled", "apple_changed_login",
  "connection_failed", "apple_auth_rejected", "account_action_required", "apple_unavailable",
]);

const isFirstGroup = (r: RowDto) => r.source === "removed" || r.source === "link";

function fold(s: string): string {
  return s.toLocaleLowerCase("ru").replace(/ё/g, "е").trim();
}

/** Для поиска: нижний регистр, ё → е, всё, кроме букв и цифр, — пробел, пробелы схлопнуты. */
function norm(s: string): string {
  return fold(s).replace(/[^\p{Alphabetic}\p{N}]+/gu, " ").trim();
}

const LATIN: Record<string, string> = {
  а: "a", б: "b", в: "v", г: "g", д: "d", е: "e", ж: "zh", з: "z", и: "i", й: "y", к: "k", л: "l", м: "m",
  н: "n", о: "o", п: "p", р: "r", с: "s", т: "t", у: "u", ф: "f", х: "h", ц: "ts", ч: "ch", ш: "sh",
  щ: "sch", ъ: "", ы: "y", ь: "", э: "e", ю: "yu", я: "ya", x: "ks",
};

/** Кириллица латиницей, x = ks: «телеграм» = «telegram», «яндекс» = «yandex». */
function translit(s: string): string {
  return [...s].map((c) => LATIN[c] ?? c).join("");
}

/** Каждое слово запроса есть в строке: из 3+ символов — где угодно, короче — с начала слова. */
function hasWords(hay: string, query: string): boolean {
  const words = hay.split(" ");
  return query.split(" ").every((w) => ([...w].length >= 3 ? hay.includes(w) : words.some((h) => h.startsWith(w))));
}

const EN_TO_RU: Record<string, string> = {
  q: "й", w: "ц", e: "у", r: "к", t: "е", y: "н", u: "г", i: "ш", o: "щ", p: "з", "[": "х", "]": "ъ",
  a: "ф", s: "ы", d: "в", f: "а", g: "п", h: "р", j: "о", k: "л", l: "д", ";": "ж", "'": "э",
  z: "я", x: "ч", c: "с", v: "м", b: "и", n: "т", m: "ь", ",": "б", ".": "ю", "`": "ё",
};

/** Перевод ошибочной английской раскладки QWERTY → ЙЦУКЕН. */
export function switchEnToRu(s: string): string {
  return [...s].map((c) => EN_TO_RU[c] ?? c).join("");
}

function baseMatch(h: string, ht: string, q: string): boolean {
  if (!q) return true;
  const qt = translit(q);
  if (hasWords(h, q) || hasWords(ht, qt)) return true;
  if (!q.includes(" ") && [...q].length >= 4) {
    const hc = h.replace(/ /g, "");
    const htc = ht.replace(/ /g, "");
    if (hc.includes(q) || htc.includes(qt)) return true;
  }
  return false;
}

/** Совпадение по словам, транслиту, слитному написанию и раскладке QWERTY→ЙЦУКЕН.
 * Правило синхронизировано с `search_matches` в Rust. Пустой запрос совпадает со всем. */
export function matchesQuery(name: string, query: string): boolean {
  const q = norm(query);
  if (q === "") return true;
  const h = norm(name);
  const ht = translit(h);
  if (baseMatch(h, ht, q)) return true;
  const lower = query.toLowerCase();
  const hasCyr = /\p{Script=Cyrillic}/u.test(lower);
  const hasEn = /[a-z.,;'\[\]`]/.test(lower);
  if (!hasCyr && hasEn) {
    const switched = norm(switchEnToRu(lower));
    if (switched && baseMatch(h, ht, switched)) return true;
  }
  return false;
}

export interface BrandFilter {
  key: string;
  label: string;
  terms: string[];
}

export const BRAND_FILTERS: BrandFilter[] = [
  { key: "sber", label: "Сбер", terms: ["сбер", "сбол", "sber", "sbol"] },
  { key: "tbank", label: "Т-Банк", terms: ["т-банк", "тинькофф", "тинькоф", "tbank", "tinkoff"] },
  { key: "alfa", label: "Альфа", terms: ["альфа", "alfa"] },
  { key: "vtb", label: "ВТБ", terms: ["втб", "vtb"] },
  { key: "gpb", label: "Газпромбанк", terms: ["газпромбанк", "гпб", "gazprombank", "gpb"] },
  { key: "rshb", label: "РСХБ", terms: ["рсхб", "россельхозбанк", "rshb"] },
  { key: "mts", label: "МТС", terms: ["мтс", "mts"] },
  { key: "vk", label: "VK / Mail", terms: ["vk", "вк", "mail", "одноклассники", "юла"] },
  { key: "avito", label: "Авито", terms: ["авито", "avito"] },
  { key: "zvuk", label: "Звук", terms: ["звук", "сберзвук", "zvuk", "sberzvuk", "zvooq"] },
];

function brandTermsForQuery(query: string): string[] {
  const candidates = [norm(query)];
  const lower = query.toLowerCase();
  if (!/\p{Script=Cyrillic}/u.test(lower) && /[a-z.,;'\[\]`]/.test(lower)) {
    const sw = norm(switchEnToRu(lower));
    if (sw) candidates.push(sw);
  }
  for (const nq of candidates) {
    if (!nq || nq.includes(" ")) continue;
    const hit = BRAND_FILTERS.find((b) =>
      b.terms.some((t) => {
        const nt = norm(t);
        const qLen = [...nq].length;
        const tLen = [...nt].length;
        return nq === nt || (qLen >= 4 && nt.startsWith(nq)) || (tLen >= 4 && nq.startsWith(nt));
      }),
    );
    if (hit) return hit.terms;
  }
  return [];
}

/** Поиск по имени и по любому другому названию записи каталога. */
export function searchId(query: string): string | null {
  const term = query.trim();
  const number = /^(?:id)?([1-9]\d{5,11})$/i.exec(term);
  if (number) return number[1];
  return /^(?:(?:https?|itms-appss?):\/\/)?(?:apps|itunes)\.apple\.com\/(?:[a-z]{2}\/)?app\/(?:[^/?#]+\/)?id([1-9]\d{5,11})\/?(?:[?#].*)?$/i.exec(term)?.[1] ?? null;
}

export function isRawAppId(query: string): boolean {
  return /^(?:id)?([1-9]\d{5,11})$/i.test(query.trim());
}

export function looksLikeLink(query: string): boolean {
  const term = query.trim();
  if (!term) return false;
  return /(?:apps|itunes)\.apple\.com\//i.test(term) || /^(?:https?:\/\/|itms-appss?:\/\/)/i.test(term) || searchId(term) !== null;
}

function rowSearchFields(r: RowDto): string[] {
  return [r.name, ...r.aliases, r.bundle_id, r.seller ?? ""].filter(Boolean);
}

export function matchesBrand(r: RowDto, brandKey: string | null | undefined): boolean {
  if (!brandKey) return true;
  const brand = BRAND_FILTERS.find((b) => b.key === brandKey);
  if (!brand) return true;
  const fields = rowSearchFields(r);
  return brand.terms.some((t) => fields.some((f) => matchesQuery(f, t)));
}

export function matchesRow(r: RowDto, query: string): boolean {
  const id = searchId(query);
  if (id) return String(r.track_id) === id;
  if (r.bundle_id && r.bundle_id.toLowerCase() === query.trim().toLowerCase()) return true;
  const fields = rowSearchFields(r);
  if (fields.some((f) => matchesQuery(f, query))) return true;
  const extra = brandTermsForQuery(query);
  return extra.length > 0 && extra.some((t) => fields.some((f) => matchesQuery(f, t)));
}

/** Короче — в App Store не ищем, группы «В App Store» нет. */
const STORE_MIN = 3;

/** Запрос для `search_store`; `null` — короткий или пустой. */
export function storeTerm(query: string): string | null {
  const t = query.trim();
  return [...t].length >= STORE_MIN ? t : null;
}

/** Строка видна при этом запросе. Строка App Store — ответ на свой запрос (`store_term`): имя может
 * и не совпадать; ответ на прежний запрос скрыт (выбранная остаётся в «скрыто фильтром»). */
function shownFor(r: RowDto, query: string): boolean {
  if (r.source !== "store") return matchesRow(r, query);
  const t = storeTerm(query);
  return t !== null && (fold(r.store_term ?? "") === fold(t) || matchesRow(r, query));
}

/** Есть версия новее: обе версии известны, разные, и на телефоне не новее и не та же (Rust). */
export function hasNewer(r: RowDto): boolean {
  return !r.offloaded && r.installed_version !== null && !!r.available_version && r.installed_version !== r.available_version && r.install_state !== "installed";
}

export type Chip = "available" | "removed" | "history" | "phone" | "all";

const CHIPS: { key: Chip; label: string }[] = [
  { key: "available", label: "Доступные мне" },
  { key: "removed", label: "Удалённые из РФ" },
  { key: "history", label: "История Apple ID" },
  { key: "phone", label: "На iPhone" },
  { key: "all", label: "Весь каталог" },
];

export interface FilterOpts {
  withPhone?: boolean;
  historyIds?: Set<number>;
  onlyRemoved?: boolean;
  onlyMissingPurchases?: boolean;
  purchaseIds?: Set<number> | null;
  onlyUpdates?: boolean;
  onlyOffloaded?: boolean;
  brand?: string | null;
  historySort?: "date" | "name";
  owned?: OwnedMap;
}

function normalizeOpts(opts: FilterOpts | boolean | undefined): FilterOpts {
  return typeof opts === "boolean" ? { withPhone: opts } : (opts ?? {});
}

/** Без телефона раздел «На iPhone» не показываем. */
export function chipList(withPhone: boolean): { key: Chip; label: string }[] {
  return withPhone ? CHIPS : CHIPS.filter((c) => c.key !== "phone");
}

/** Стрелки в разделах (roving tabindex): куда перевести фокус; `null` — клавиша не наша. */
export function rovingIndex(key: string, current: number, n: number): number | null {
  if (key === "ArrowRight" || key === "ArrowDown") return (current + 1) % n;
  if (key === "ArrowLeft" || key === "ArrowUp") return (current - 1 + n) % n;
  if (key === "Home") return 0;
  if (key === "End") return n - 1;
  return null;
}

export type GroupKey = "buy" | "history" | "phone" | "catalog" | "store";

function groupOf(r: RowDto): GroupKey {
  if (isFirstGroup(r)) return "catalog";
  if (r.source === "store") return "store";
  if (r.source === "history") return "history";
  return r.source === "phone" ? "phone" : "buy";
}

function isConfirmedAvailable(r: RowDto, owned?: OwnedMap): boolean {
  if (r.other_account) return false;
  if (r.source !== "removed") return true;
  if (r.has_saved_copy || r.owned === true) return true;
  return owned?.get(r.track_id)?.kind === "yes";
}

function inChip(r: RowDto, chip: Chip, opts: FilterOpts, query: string): boolean {
  const withPhone = opts.withPhone ?? true;
  switch (chip) {
    case "available": {
      if (r.other_account) return false;
      const searching = query.trim() !== "" || Boolean(opts.brand);
      return isConfirmedAvailable(r, opts.owned) || searching;
    }
    case "removed":
      return r.removed_from_ru || r.source === "removed";
    case "history":
      return opts.historyIds ? opts.historyIds.has(r.track_id) : r.source === "history";
    case "phone":
      return withPhone && (r.installed_version !== null || Boolean(r.offloaded));
    case "all":
      return true;
  }
}

function matchesFilters(r: RowDto, chip: Chip, query: string, opts: FilterOpts): boolean {
  if (!inChip(r, chip, opts, query) || !shownFor(r, query)) return false;
  if (opts.brand && !matchesBrand(r, opts.brand)) return false;
  if (opts.onlyRemoved && !(r.removed_from_ru || r.source === "removed")) return false;
  if (chip === "phone" && opts.onlyUpdates && !hasNewer(r)) return false;
  if (chip === "phone" && opts.onlyOffloaded && !r.offloaded) return false;
  if (chip === "history" && opts.onlyMissingPurchases && opts.purchaseIds?.has(r.track_id)) return false;
  return true;
}

/** Счётчики на разделах: каждый с учётом поиска. */
export function chipCounts(rows: RowDto[], query: string, optsOrWithPhone: FilterOpts | boolean = true): Record<Chip, number> {
  const opts = normalizeOpts(optsOrWithPhone);
  const found = rows.filter((r) => shownFor(r, query));
  const out = {} as Record<Chip, number>;
  for (const { key } of CHIPS) out[key] = found.filter((r) => inChip(r, key, opts, query)).length;
  return out;
}

const TITLES: Record<GroupKey, string> = {
  buy: "Мои покупки",
  history: "Из истории покупок",
  phone: "С этого iPhone",
  catalog: "Удалённые из App Store",
  store: "В App Store",
};

/** Группы «Выбора» после раздела, поиска и фильтров. Впереди — ваши покупки и история, затем телефон, каталог и App Store. */
export function visibleGroups(
  rows: RowDto[],
  chip: Chip,
  query: string,
  optsOrWithPhone: FilterOpts | boolean = true,
): { key: GroupKey; title: string; rows: RowDto[] }[] {
  const opts = normalizeOpts(optsOrWithPhone);
  if (chip === "history") {
    const historyRows = rows
      .filter((r) => matchesFilters(r, "history", query, opts))
      .sort((a, b) =>
        opts.historySort === "name"
          ? a.name.localeCompare(b.name, "ru")
          : (b.purchased_at ?? "").localeCompare(a.purchased_at ?? "") || a.name.localeCompare(b.name, "ru"),
      );
    return [{ key: "history", title: TITLES.history, rows: historyRows }];
  }
  const shown = rows.filter((r) => matchesFilters(r, chip, query, opts));
  const keys: GroupKey[] = ["buy", "history", "phone", "catalog"];
  const effectiveKeys = rows.some((r) => r.source === "history") ? keys : keys.filter((k) => k !== "history");
  if (storeTerm(query) !== null) effectiveKeys.push("store");
  return effectiveKeys.map((key) => ({ key, title: TITLES[key], rows: shown.filter((r) => groupOf(r) === key) }));
}

/** Сколько выбранных строк не видно из-за раздела, поиска или фильтров. */
export function hiddenCount(chosen: RowDto[], chip: Chip, query: string, optsOrWithPhone: FilterOpts | boolean = true): number {
  const opts = normalizeOpts(optsOrWithPhone);
  return chosen.filter((r) => !matchesFilters(r, chip, query, opts)).length;
}

/** Надпись нижней панели без размера. */
export function selectionLabel(count: number, hidden: number): string {
  if (!count) return "Ничего не выбрано";
  return hidden ? `Выбрано ${count} · ${hidden} скрыто фильтром` : `Выбрано ${count}`;
}

/** «Выбрать все в группе»: что выбирается и выбрано ли уже всё. Уже стоящие той же версии пропускаются. */
export function groupPick(rows: RowDto[], selectable: (r: RowDto) => boolean, selected: Set<number>): { ids: number[]; allOn: boolean } {
  // уже стоит та же (или новее) версия — переставлять незачем
  const ids = rows.filter((r) => selectable(r) && r.install_state !== "installed").map((r) => r.track_id);
  return { ids, allOn: ids.length > 0 && ids.every((id) => selected.has(id)) };
}

export function emptySearchText(query: string): string {
  return `Ничего не нашлось по «${query.trim()}». Попробуйте другое название или проверьте историю покупок.`;
}

const MB = 1024 * 1024;
const GB = 1024 * MB;

const bytesText = (bytes: number) => (bytes >= GB ? `${(bytes / GB).toFixed(1).replace(".", ",")} ГБ` : `${Math.max(1, Math.round(bytes / MB))} МБ`);

/** Колонка «Размер»: неизвестен — «—». */
export function sizeText(bytes: number | null): string {
  return bytes === null ? "—" : bytesText(bytes);
}

/** «Выбрано N · ≈ размер»: сумма известных размеров; часть неизвестна — «+»; ни одного — без размера. */
export function selectionSummary(rows: RowDto[]): { count: number; size: string | null } {
  const known = rows.filter((r) => r.size_bytes !== null);
  if (!known.length) return { count: rows.length, size: null };
  const bytes = known.reduce((s, r) => s + (r.size_bytes ?? 0), 0);
  return { count: rows.length, size: `≈ ${bytesText(bytes)}${known.length < rows.length ? "+" : ""}` };
}

/** Пришли покупки: группа «Пропали из App Store» остаётся как на экране (права там уже
 * проверены), остальное берётся из нового списка. */
export function mergePurchases(current: RowDto[], incoming: RowDto[]): RowDto[] {
  const first = current.filter(isFirstGroup);
  const ids = new Set(first.map((r) => r.track_id));
  const rest = incoming.filter((r) => !isFirstGroup(r) && !ids.has(r.track_id));
  for (const r of rest) ids.add(r.track_id);
  // копии и строки App Store, которых нет среди покупок, не пропадают с экрана (и их галочки тоже)
  const kept = current.filter((r) => (r.source === "saved" || r.source === "store" || r.source === "history") && !ids.has(r.track_id));
  return [...first, ...rest, ...kept];
}

/** Ответ App Store на запрос `term`: прежние невыбранные строки App Store уходят, выбранные остаются;
 * то, что уже есть на экране, второй раз не добавляется. */
export function replaceStoreRows(rows: RowDto[], incoming: RowDto[], selected: Set<number>, term: string): RowDto[] {
  const kept = dropStoreRows(rows, selected);
  const ids = new Set(kept.map((r) => r.track_id));
  const added = incoming.filter((r) => !ids.has(r.track_id) && ids.add(r.track_id)).map((r) => ({ ...r, store_term: term }));
  return [...kept, ...added];
}

/** Запрос стёрт или стал короче трёх букв: невыбранные строки App Store убрать. */
export function dropStoreRows(rows: RowDto[], selected: Set<number>): RowDto[] {
  return rows.filter((r) => r.source !== "store" || selected.has(r.track_id));
}

/** Права может проверить `check_owned`: каталог, App Store и «С этого iPhone» (кроме чужого Apple ID). */
function needsCheck(r: RowDto): boolean {
  return r.source === "removed" || r.source === "store" || (r.source === "phone" && !r.other_account);
}

/** Подсказка у нижней панели, когда телефона нет. */
export const NO_PHONE_HINT = "Подключите iPhone, чтобы вернуть. Без него можно только скачать копии";

/** Нижняя панель: «Вернуть N» (нужен телефон; ставим на iPhone — «Вернуть N на iPhone») и «Только скачать N» (и без телефона). */
export function barState(count: number, hasPhone: boolean, toIphone = false): { go: { text: string; disabled: boolean }; only: { text: string; disabled: boolean }; hint: string | null } {
  return {
    go: { text: count ? `Вернуть ${count}${toIphone ? " на iPhone" : ""}` : "Вернуть", disabled: count === 0 || !hasPhone },
    only: { text: count ? `Только скачать ${count}` : "Только скачать", disabled: count === 0 },
    hint: hasPhone ? null : NO_PHONE_HINT,
  };
}

/** Итог проверки прав в строку: права, доступная версия и состояние на телефоне. */
export function applyOwnedRow(rows: RowDto[], ev: OwnedEvent): RowDto[] {
  if (ev.error) return rows;
  return rows.map((r) =>
    r.track_id === ev.track_id
      ? { ...r, owned: ev.owned, available_version: ev.available_version, install_state: ev.install_state }
      : r,
  );
}

/** Строка по ссылке встаёт наверх; если такая уже есть, обновляется на месте. */
export function addLinkRow(rows: RowDto[], added: RowDto): RowDto[] {
  if (rows.some((r) => r.track_id === added.track_id)) {
    return rows.map((r) => (r.track_id === added.track_id ? { ...r, owned: added.owned ?? r.owned } : r));
  }
  return [added, ...rows];
}

function fromOwned(owned: boolean | null, source?: RowSource): OwnedState {
  if (owned === true) return { kind: "yes" };
  if (owned === false) return { kind: "no" };
  if (source === "history") return { kind: "yes" };
  return { kind: "idle" };
}

export function initialOwned(rows: RowDto[]): OwnedMap {
  return new Map(rows.map((r) => [r.track_id, fromOwned(r.owned, r.source)]));
}

/** Записи каталога и строки «С этого iPhone» (кроме чужого Apple ID), которые ещё не проверены. */
export function idsToCheck(rows: RowDto[]): number[] {
  return rows.filter((r) => needsCheck(r) && r.owned === null).map((r) => r.track_id);
}

export function applyOwned(map: OwnedMap, ev: OwnedEvent): OwnedMap {
  const m = new Map(map);
  if (ev.error?.code === "app_gone") {
    m.set(ev.track_id, { kind: "gone" });
  } else if (ev.error) {
    m.set(ev.track_id, { kind: "error", error: ev.error });
    if (STOPS_CHECK.has(ev.error.code)) {
      for (const [id, s] of m) if (s.kind === "checking") m.set(id, { kind: "error", error: ev.error });
    }
  } else {
    m.set(ev.track_id, fromOwned(ev.owned));
  }
  return m;
}

/** Видимые строки в статусе `idle`: если их немного (`<= limit`), можно проверить автоматически. */
export function idleRowsForAutoCheck(groups: { rows: RowDto[] }[], map: OwnedMap, limit = 6): number[] {
  const ids: number[] = [];
  const seen = new Set<number>();
  for (const g of groups) {
    for (const r of g.rows) {
      if (!needsCheck(r) || r.has_saved_copy) continue;
      const st = map.get(r.track_id);
      if (st && st.kind !== "idle") continue;
      if (seen.has(r.track_id)) continue;
      seen.add(r.track_id);
      ids.push(r.track_id);
      if (ids.length > limit) return [];
    }
  }
  return ids;
}

/** Что ещё ждёт `check_owned`: новый вызов отменяет прежний, поэтому после покупок шлём всё ждущее
 * (каталог и строки «С этого iPhone»). */
export function pendingChecks(rows: RowDto[], map: OwnedMap): number[] {
  return rows
    .filter(needsCheck)
    .filter((r) => map.get(r.track_id)?.kind === "checking")
    .map((r) => r.track_id);
}

/** Видимые при поиске/фильтре строки, которые ещё проверяются (порядок экрана): Rust
 * (`owned_visible`) проверяет их первыми. */
export function visibleChecks(groups: { rows: RowDto[] }[], map: OwnedMap): number[] {
  return groups.flatMap((g) => g.rows).filter((r) => map.get(r.track_id)?.kind === "checking").map((r) => r.track_id);
}

/** Новый `check_owned` отменяет прежний, поэтому с повторяемой строкой отправляем и все ждущие. */
export function recheckIds(map: OwnedMap, id: number): number[] {
  const waiting = [...map].filter(([k, s]) => k !== id && s.kind === "checking").map(([k]) => k);
  return [id, ...waiting];
}

export type CellTone = "ok" | "plain" | "muted" | "warn" | "checking" | "retry" | "idle";

/** Ячейка «На этом Apple ID». Правила по порядку, первое совпавшее. */
export function ownedCell(r: RowDto, s: OwnedState | undefined, toIphone: boolean): { text: string; tone: CellTone } {
  if (r.ipad_only && toIphone) return { text: "только для iPad", tone: "warn" };
  if (r.other_account) return { text: r.purchaser_masked ? `Куплено на другом Apple ID (${r.purchaser_masked})` : "Куплено на другом Apple ID", tone: "warn" };
  if (r.unknown_account) return { text: "Неизвестный Apple ID", tone: "muted" };
  if (r.has_saved_copy) return { text: "Есть копия на компьютере", tone: "plain" };
  if (r.source === "history") {
    if (s?.kind === "checking") return { text: "Проверяем…", tone: "checking" };
    if (s?.kind === "gone") return { text: "Apple больше не отдаёт", tone: "muted" };
    if (s?.kind === "no") return { text: "Нет на вашем Apple ID", tone: "muted" };
    if (s?.kind === "error") return { text: "Не удалось проверить · повторить", tone: "retry" };
    return { text: "В истории Apple ID", tone: "ok" };
  }
  if (r.source === "removed" || r.source === "phone" || r.source === "store") {
    if (!s || s.kind === "idle") return { text: "Проверить", tone: "idle" };
    if (s.kind === "checking") return { text: "Проверяем…", tone: "checking" };
    if (s.kind === "gone") return { text: "Apple больше не отдаёт", tone: "muted" };
    if (s.kind === "no") return { text: "Нет на вашем Apple ID", tone: "muted" };
    if (s.kind === "error") return { text: "Не удалось проверить · повторить", tone: "retry" };
    return { text: "Куплено", tone: "ok" };
  }
  if (r.source === "purchase") return { text: "Куплено", tone: "ok" };
  if (r.source === "link") return s?.kind === "yes" ? { text: "Куплено", tone: "ok" } : { text: "добавлено по ссылке", tone: "muted" };
  return { text: "", tone: "muted" };
}

/** Ячейка «На iPhone»: что стоит и какая версия новее. */
export function phoneCell(r: RowDto, withPhone: boolean): { have: string; newer: string | null } {
  if (!withPhone) return { have: "—", newer: null };
  if (r.offloaded) return { have: "сгружено ☁️", newer: null };
  if (r.installed_version === null) return { have: "не установлено", newer: null };
  return { have: r.installed_version || "есть", newer: hasNewer(r) ? r.available_version : null };
}

/** Форматирует `YYYY-MM-DD` в «скачано ДД.ММ.ГГГГ». */
export function formatPurchasedDate(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(iso.trim());
  return m ? `скачано ${m[3]}.${m[2]}.${m[1]}` : null;
}

function brandPrefix(r: RowDto): string | null {
  if (!r.disguised) return null;
  const alias = r.aliases[0]?.trim();
  if (!alias || matchesQuery(r.name, alias)) return null;
  return alias;
}

/** Строка под названием: настоящий бренд (у клонов), откуда приложение, версия и дата покупки. */
export function subLine(
  r: RowDto,
  s: OwnedState | undefined,
  toIphone: boolean,
  opts: { phoneIos?: string | null; chosen?: ChosenVersion | null },
): { text: string; tone: CellTone; note?: string } {
  if (opts.chosen) return { text: opts.chosen.display ? `версия ${opts.chosen.display} (выбрана)` : "выбрана другая версия", tone: "plain" };
  const tooOld = toIphone ? tooOldNote(r.min_ios, opts.phoneIos ?? null) : null;
  if (tooOld) return { text: tooOld, tone: "warn", note: downloadOnlyNote(opts.phoneIos ?? "") };
  const base = subBase(r, s);
  const parts = [
    brandPrefix(r),
    base.text,
    r.source !== "store" && r.installed_version === null && r.available_version ? `доступно ${r.available_version}` : null,
    formatPurchasedDate(r.purchased_at),
  ].filter(Boolean);
  return { ...base, text: parts.join(" · ") };
}

function subBase(r: RowDto, s: OwnedState | undefined): { text: string; tone: CellTone; note?: string } {
  switch (r.source) {
    case "removed":
      return { text: "удалено из российского App Store", tone: "muted" };
    case "purchase":
      return { text: r.removed_from_ru ? "удалено из App Store" : "в ваших покупках", tone: "muted" };
    case "phone":
      return { text: r.version ? `с телефона ${r.version}` : "с этого iPhone", tone: "muted" };
    case "store": {
      const text = r.available_version ? `доступно ${r.available_version}` : "в App Store";
      return s?.kind === "no" ? { text, tone: "muted", note: NAMESAKE_NOTE } : { text, tone: "muted" };
    }
    case "history":
      return { text: r.removed_from_ru ? "из истории · удалено из App Store" : "из истории покупок", tone: "muted" };
    case "saved":
      return { text: "копия на компьютере", tone: "muted" };
    default:
      return { text: "добавлено по ссылке", tone: "muted" };
  }
}

/** Состояние строки для экранного диктора по ячейке «На этом Apple ID». Невыбираемая остаётся в порядке Tab
 * (`aria-disabled`, а не `disabled`) и называет причину; «Проверить» / «повторить» — обычная кнопка. */
export function rowA11y(name: string, owned: { text: string; tone: CellTone }, enabled: boolean, isSelected: boolean): { pressed: "true" | "false" | null; disabled: boolean; label: string | null } {
  if (owned.tone === "retry") return { pressed: null, disabled: false, label: null };
  if (owned.tone === "idle") return { pressed: null, disabled: false, label: `${name}: проверить наличие на этом Apple ID` };
  if (!enabled) return { pressed: "false", disabled: true, label: `${name}, не выбрать: ${owned.text}` };
  return { pressed: String(isSelected) as "true" | "false", disabled: false, label: null };
}

/** Запись каталога можно выбрать, если покупка подтверждена или копия уже лежит на компьютере.
 * Строку из истории покупок этого Apple ID можно выбрать сразу (пока явно не отклонена). */
export function canSelect(r: RowDto, s: OwnedState | undefined, targetIphone = false): boolean {
  if (r.ipad_only && targetIphone) return false;
  if (r.other_account) return false;
  if (r.source === "history") return (s?.kind !== "no" && s?.kind !== "gone") || r.has_saved_copy;
  if (r.source !== "removed" && r.source !== "phone" && r.source !== "store") return true;
  return s?.kind === "yes" || r.has_saved_copy;
}

const PALETTE = ["#2F6F6A", "#3A5A98", "#8A4F9E", "#B5523B", "#3E8E5A", "#A07A1F", "#4F6D7A", "#9B3D5C"];

export function iconFor(r: RowDto): { letter: string; color: string } {
  if (r.letter && r.color) return { letter: r.letter, color: r.color };
  const ch = r.name.match(/[\p{L}\p{N}]/u)?.[0];
  let h = 0;
  for (const c of r.name) h = (h * 31 + c.codePointAt(0)!) >>> 0;
  return {
    letter: r.letter ?? (ch ? ch.toLocaleUpperCase("ru") : "?"),
    color: r.color ?? PALETTE[h % PALETTE.length],
  };
}

/** Светлый фон значка (жёлтый Т-Банка): букву тогда пишем тёмной. Яркость по WCAG. */
export function isLight(color: string): boolean {
  const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(color);
  if (!m) return false;
  const lin = (x: string) => {
    const c = parseInt(x, 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(m[1]) + 0.7152 * lin(m[2]) + 0.0722 * lin(m[3]) > 0.45;
}

/** Третья строка «В App Store» без прав: тёзка — не обязательно то самое приложение. */
export const NAMESAKE_NOTE = "Если у вас было приложение с таким названием, это могло быть другое — удалённое или скрытое";

/** Подсказка под группой «В App Store»: где вернуть скрытую покупку. */
export const HIDDEN_PURCHASES_HINT = "Скрытые покупки: App Store → аватар → ваше имя → Скрытые покупки → Показать";

/** Подсказка под группой «С этого iPhone». */
export const SOURCE_HINT = "Само приложение с телефона не забрать — копию скачаем с Apple по номеру. Работает, если приложение есть на Apple ID";

/** Подсказка на «Входе» после «Войти в этот Apple ID» у строки, купленной на другом Apple ID. */
export const OTHER_ID_LOGIN_NOTE = "Войдите в Apple ID, с которого скачано это приложение";

/** Выбор «Телефон-источник» над группой: только при двух и больше подключённых. Цель помечена. */
export function sourceChoices(phones: PhoneDto[], source: string | null): { udid: string; label: string; selected: boolean }[] | null {
  if (phones.length < 2) return null;
  return phones.map((p) => ({ udid: p.udid, label: p.target ? `${p.name} (сюда ставим)` : p.name, selected: p.udid === source }));
}

/** Другой источник: строки группы «С этого iPhone» заменяются новыми, остальные остаются. */
export function replacePhoneRows(rows: RowDto[], incoming: RowDto[]): RowDto[] {
  const rest = rows.filter((r) => r.source !== "phone");
  const ids = new Set(rest.map((r) => r.track_id));
  return [...rest, ...incoming.filter((r) => !ids.has(r.track_id))];
}

/** Пришли покупки (`purchases`), помеченные источником `tag`. Человек уже выбрал другой (`chosen`,
 * `set_source_phone`) — строки группы на экране остаются, остальное берётся новое, а группу надо
 * перестроить (`stale`). Без явного выбора событие берётся как есть. */
export function purchasesForSource(current: RowDto[], incoming: RowDto[], tag: string | null, chosen: string | null): { rows: RowDto[]; stale: boolean } {
  if (chosen === null || tag === chosen) return { rows: incoming, stale: false };
  return { rows: replacePhoneRows(incoming, current.filter((r) => r.source === "phone")), stale: true };
}

/** «Проверено N из M» у «Проверить весь каталог»; `null` — не запускали. */
export function sweepText(p: SweepDto | null): string | null {
  if (!p) return null;
  // команда ещё не ответила, сколько всего
  if (p.running && p.total === 0) return "Проверяем…";
  if (!p.running && p.checked >= p.total) return "Весь каталог проверен";
  return `Проверено ${p.checked} из ${p.total}`;
}

/** Кнопка «Проверить весь каталог»: с входом, не во время проверки и пока есть что проверить. */
export function showSweepButton(p: SweepDto | null, loggedIn: boolean): boolean {
  return loggedIn && (!p || (!p.running && p.checked < p.total));
}

/** Обновившимся с 0.3.5: аккаунт сохранён, но вход мёртв на новом движке ipatool —
 * вместо россыпи ошибок показываем один баннер «войти заново». Сбой сети — не про вход. */
export function needsRelogin(email: string | null, purchasesCode: string | null, map: OwnedMap): boolean {
  if (!email) return false;
  if (purchasesCode === "not_logged_in") return true;
  for (const s of map.values()) if (s.kind === "error" && s.error.code === "not_logged_in") return true;
  return false;
}

/** Бейдж «Новое»: запись каталога, о выпуске которой сказал Rust (`release_badges`). */
export function isNewRow(r: RowDto, newIds: Set<number>): boolean {
  return r.source === "removed" && newIds.has(r.track_id);
}

/** Перед проверкой всего каталога: его строки с ошибкой снова «проверяем…». */
export function retryCatalogErrors(rows: RowDto[], map: OwnedMap): OwnedMap {
  const m = new Map(map);
  for (const r of rows) if (r.source === "removed" && m.get(r.track_id)?.kind === "error") m.set(r.track_id, { kind: "checking" });
  return m;
}
