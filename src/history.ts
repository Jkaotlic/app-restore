// «Найти всё, что вы скачивали» (история покупок Apple): тексты и слияние строк. Без DOM.
import { idsToCheck, initialOwned, pendingChecks, type OwnedMap } from "./rows";
import type { HistoryOutcome, RowDto } from "./types";

/** Подсказка под группой «Из истории покупок». */
export const HISTORY_HINT = "Приложения из истории этого Apple ID готовы к восстановлению.";

function apps(n: number): string {
  const d = n % 10;
  const dd = n % 100;
  if (d === 1 && dd !== 11) return "приложение";
  if (d >= 2 && d <= 4 && (dd < 12 || dd > 14)) return "приложения";
  return "приложений";
}

/** Что будет, до открытия окна Apple: это последовательность, поэтому с номерами. */
export const HISTORY_STEPS = [
  "Войдите своим Apple ID на странице Apple",
  "Пролистайте список покупок вниз до самого конца — так Apple подгружает все приложения",
  "Когда появится «Готово», закройте окно Apple. Найденное сохранится и появится в поиске",
];

/** Пока окно открыто: до первой пачки ждём входа. */
export function historyProgressText(found: number): string {
  return found ? `Найдено ${found} ${apps(found)}…` : "Окно Apple открыто — войдите своим Apple ID…";
}

/** Итог без ошибки: всего в истории и сколько из них новых для «Выбора». */
export function historyResultText(found: number, fresh: number): string {
  if (!found) return "Готово: в истории покупок приложений для iPhone не нашлось";
  if (!fresh) return `Готово: в истории ${found} ${apps(found)} — все уже есть в списке`;
  return `Готово: в истории ${found} ${apps(found)}, новых ${fresh} — в группе «Из истории покупок»`;
}

/** Новые строки истории в конец; то, что уже на экране, второй раз не добавляется. */
export function mergeHistoryRows(rows: RowDto[], incoming: RowDto[]): RowDto[] {
  const isPlaceholder = (r: RowDto, name: string) => name === `Приложение ${r.track_id}`;
  const history = new Map(incoming.map((r) => [r.track_id, r]));
  const merged = rows.map((row) => {
    const saved = history.get(row.track_id);
    if (!saved) return row;
    history.delete(row.track_id);
    // Результат сетевого поиска исчезает при смене запроса. Запись из истории остаётся.
    if (row.source === "store") {
      const extraAliases = isPlaceholder(row, row.name) ? [] : [row.name];
      const aliases = [...new Set([...saved.aliases, ...row.aliases, ...extraAliases])].filter((alias) => alias !== saved.name);
      return {
        ...saved,
        bundle_id: row.bundle_id || saved.bundle_id,
        installed_version: row.installed_version ?? saved.installed_version,
        available_version: row.available_version ?? saved.available_version,
        size_bytes: row.size_bytes ?? saved.size_bytes,
        min_ios: row.min_ios ?? saved.min_ios,
        ipad_only: row.ipad_only || saved.ipad_only,
        seller: saved.seller ?? row.seller ?? null,
        purchased_at: saved.purchased_at ?? row.purchased_at ?? null,
        removed_from_ru: row.removed_from_ru || saved.removed_from_ru,
        disguised: Boolean(row.disguised || saved.disguised),
        category: saved.category ?? row.category,
        letter: saved.letter ?? row.letter,
        color: saved.color ?? row.color,
        aliases,
      };
    }
    const name = row.source === "history" && !isPlaceholder(row, saved.name) ? saved.name : row.name;
    const extra = [row.name, saved.name].filter((n) => !isPlaceholder(row, n));
    const aliases = [...new Set([...row.aliases, ...saved.aliases, ...extra])].filter((alias) => alias !== name);
    const purchased_at = saved.purchased_at ?? row.purchased_at ?? null;
    const removed_from_ru = row.removed_from_ru || saved.removed_from_ru;
    const seller = row.seller ?? saved.seller ?? null;
    const disguised = Boolean(row.disguised || saved.disguised);
    const category = row.category ?? saved.category;
    const letter = row.letter ?? saved.letter;
    const color = row.color ?? saved.color;
    const sameMeta =
      purchased_at === (row.purchased_at ?? null) &&
      removed_from_ru === row.removed_from_ru &&
      seller === (row.seller ?? null) &&
      disguised === Boolean(row.disguised) &&
      category === row.category &&
      letter === row.letter &&
      color === row.color;
    return sameMeta && name === row.name && aliases.length === row.aliases.length && aliases.every((alias, i) => alias === row.aliases[i])
      ? row
      : { ...row, name, aliases, purchased_at, removed_from_ru, seller, disguised, category, letter, color };
  });
  return [...merged, ...history.values()];
}

/** Итог истории на «Выборе»: строки после слияния, реально добавленные (для «новых N») и что
 * отправить в `check_owned`. `check = null` — среди добавленных нечего проверять: пустой список
 * для Rust — «стоп», он остановил бы и «Проверить весь каталог». */
export function takeHistory(rows: RowDto[], owned: OwnedMap, incoming: RowDto[]): { rows: RowDto[]; added: RowDto[]; owned: OwnedMap; check: number[] | null } {
  const merged = mergeHistoryRows(rows, incoming);
  const added = merged.slice(rows.length);
  const map = new Map(owned);
  for (const [id, o] of initialOwned(added)) if (!map.has(id)) map.set(id, o);
  return { rows: merged, added, owned: map, check: idsToCheck(added).length ? pendingChecks(merged, map) : null };
}

/** На активном «Выборе» применяется только итог того же нормализованного Apple ID. */
export function takeHistoryForAccount(rows: RowDto[], owned: OwnedMap, outcome: HistoryOutcome, currentEmail: string | null): ReturnType<typeof takeHistory> | null {
  const original = accountKey(outcome.account);
  const current = accountKey(currentEmail);
  if (original === null || current === null || original !== current) return null;
  return takeHistory(rows, owned, outcome.rows);
}

/** Найденное в истории — в состоянии программы, по Apple ID: переживает уход с «Выбора». */
export type KeptHistory = { email: string | null; rows: RowDto[] } | null;

function accountKey(email: string | null): string | null {
  const key = email?.trim().toLowerCase() ?? "";
  return key || null;
}

/** Итог `history` пришёл (на любом экране): дописать к строкам исходного Apple ID из события. */
export function rememberHistory(kept: KeptHistory, outcome: HistoryOutcome): KeptHistory {
  const email = accountKey(outcome.account);
  const base = kept && kept.email === email ? kept.rows : [];
  return { email, rows: mergeHistoryRows(base, outcome.rows) };
}

/** Строки истории для «Выбора» нынешнего Apple ID; другой вход — пусто. */
export function keptHistory(kept: KeptHistory, email: string | null): RowDto[] {
  const current = accountKey(email);
  return kept && current !== null && accountKey(kept.email) === current ? kept.rows : [];
}
