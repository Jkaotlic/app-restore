// Общее состояние программы и переходы между экранами. Экраны сами строят свой DOM
// и получают уведомления о событиях Rust через `notify`.
import { invoke } from "@tauri-apps/api/core";
import { h } from "./dom";
import { showCopiesLink, stepAvailable, stepIndex, stepScreen } from "./copies";
import { pendingNote } from "./drop";
import { errorText, installsToIphone } from "./labels";
import type { ChosenVersion } from "./versions";
import type { KeptHistory } from "./history";
import type { AccountEntry, AccountMatchDto, Account, DropDto, HistoryOutcome, HistoryProgress, JobDto, OwnedEvent, PhoneDto, PurchasesProgress, RowDto, RowsDto, RunDto, SweepDto, UiError } from "./types";

export type Screen = "warning" | "accounts" | "login" | "choose" | "phone" | "done" | "copies";

export interface Job {
  track_id: number;
  name: string;
  row: RowDto;
  state: JobDto;
  fromSaved: string | null;
  /** «Только скачать»: задание заканчивается на «Сохранено», на телефон не ставится. */
  downloadOnly?: boolean;
  /** «Apple просит подождать»: когда (мс) кончится пауза повтора — для живого отсчёта. */
  waitUntil?: number;
}

export interface State {
  screen: Screen;
  account: Account | null;
  /** Монотонное поколение входа: mounted-экраны и async-ответы старого аккаунта недействительны. */
  account_generation: number;
  /** Шаг iPhone пройден с телефоном («Дальше»); false — «Продолжить без iPhone». */
  withPhone: boolean;
  /** Галочки «Выбора» при уходе на шаг iPhone («Назад»); null — начать заново. */
  choice: { selected: number[] } | null;
  jobs: Map<number, Job>;
  /** Ответ на «тот же Apple ID?»; null — ещё не ответили. */
  sameAppleId: boolean | null;
  run: RunDto | null;
  /** Итог `phone_account` для телефона `udid`; null — не проверяли (или сменился вход). */
  accountMatch: { udid: string; m: AccountMatchDto } | null;
  /** Адрес для поля входа после «Войти в Apple ID этого iPhone». Не логируется. */
  loginPrefill: string | null;
  /** Вход идёт после «Войти в Apple ID этого iPhone»: потом сразу на «Выбор». */
  switchedAccount: boolean;
  /** «Добавить Apple ID»: поле адреса пустое, а не нынешний вход. */
  addingAccount: boolean;
  /** Подсказка на «Входе» один раз (например, «Войти в этот Apple ID» с «Выбора»). */
  loginNote: string | null;
  /** Откуда пришли на «Все копии»: туда ведёт «Назад». */
  beforeCopies: Screen;
  phones: PhoneDto[];
  phonesError: UiError | null;
  /** Первый список телефонов пришёл: до этого «пусто» — это «ещё ищем», а не «не подключён». */
  phonesLoaded: boolean;
  update: string | null;
  /** macOS ждёт разрешения Связки ключей (`keychain_note`): подсказка в боковой панели. */
  keychainNote: string | null;
  /** Записи каталога с бейджем «Новое» (`release_badges`, событие `new_releases`). */
  newIds: Set<number>;
  /** Номера из перетащенного текста, которые добавятся на «Выборе» (`add_by_link`). */
  pendingLinks: number[];
  /** Итог перетаскивания вне «Выбора» и «Все копии»: подсказка в боковой панели. */
  dropNote: string | null;
  /** Копия, перетащенная в окно: «Все копии» откроются с ней. */
  pickCopy: string | null;
  /** «Другая версия…»: выбранная версия строки по trackId; нет — последняя. */
  versions: Map<number, ChosenVersion>;
  /** Очередь на «Паузе» (событие `queue_paused`): новые задания не начинаются. */
  paused: boolean;
  /** Найденное в истории покупок Apple (событие `history`), по Apple ID: «Выбор» берёт его при загрузке. */
  history: KeptHistory;
}

let markReady: () => void = () => undefined;
/** Выполнен после `session_info` при запуске: известно, вошёл ли человек. */
export const sessionReady = new Promise<void>((r) => (markReady = r));
export function sessionChecked(): void {
  markReady();
}

export const state: State = {
  screen: "warning",
  account: null,
  account_generation: 0,
  withPhone: false,
  choice: null,
  jobs: new Map(),
  sameAppleId: null,
  run: null,
  accountMatch: null,
  loginPrefill: null,
  switchedAccount: false,
  addingAccount: false,
  loginNote: null,
  beforeCopies: "accounts",
  phones: [],
  phonesError: null,
  phonesLoaded: false,
  update: null,
  keychainNote: null,
  newIds: new Set(),
  pendingLinks: [],
  dropNote: null,
  pickCopy: null,
  versions: new Map(),
  paused: false,
  history: null,
};

/** Аккаунт сменился: удалённые Rust задания, галочки, ответы про телефон и итог прошлого запуска не годятся. */
export function resetForAccount(dropped: number[]): void {
  // Positive IDs are account-scoped even after Failed/Installed, when Rust no longer reports them
  // as dropped. Negative IDs are independent installs from «Все копии» and survive the switch.
  for (const id of [...state.jobs.keys()]) {
    if (id > 0) state.jobs.delete(id);
  }
  for (const id of dropped) state.jobs.delete(id);
  state.choice = null;
  state.versions = new Map();
  state.accountMatch = null;
  state.sameAppleId = null;
  state.run = null;
}

const accountId = (account: Account | null): string | null => account?.email.trim().toLowerCase() ?? null;

/** Единственный путь входа/выхода/смены Apple ID. Событие mounted-экрану идёт после смены поколения. */
export function setAccount(account: Account | null, dropped: number[] = []): void {
  const changed = accountId(state.account) !== accountId(account);
  if (changed) {
    state.account_generation++;
    resetForAccount(dropped);
  } else {
    for (const id of dropped) state.jobs.delete(id);
  }
  state.account = account;
  refreshSidebar();
  currentScreen()?.onAccount?.();
}

/** Что экран хочет знать о событиях, пока он на виду. */
export interface Mounted {
  el: HTMLElement;
  onJob?(): void;
  onOwned?(ev: OwnedEvent): void;
  onPhones?(): void;
  onPurchasesProgress?(p: PurchasesProgress): void;
  onPurchases?(rows: RowsDto): void;
  /** Окно истории покупок Apple: прогресс (`history_progress`) и итог (`history`). */
  onHistoryProgress?(p: HistoryProgress): void;
  onHistory?(o: HistoryOutcome): void;
  /** Вход программы сменился сам (событие `account`). */
  onAccount?(): void;
  /** «Проверить весь каталог»: прогресс (событие `catalog_check`). */
  onCatalogCheck?(p: SweepDto): void;
  /** Сменились записи с бейджем «Новое» (`state.newIds`). */
  onNewReleases?(): void;
  /** Что-то перетащили в окно; без обработчика — общий путь в `main.ts`. */
  onDrop?(d: DropDto): void;
  /** Вызывается при уходе с экрана. */
  leave?(): void;
}

type ScreenFn = () => Mounted;
const screens = new Map<Screen, ScreenFn>();
let current: Mounted | null = null;
let navigationGeneration = 0;

/** Токен текущего mount; любой `go`, включая remount того же экрана, делает его старым. */
export interface NavigationToken {
  readonly generation: number;
}

export function navigationToken(): NavigationToken {
  return { generation: navigationGeneration };
}

export function register(name: Screen, fn: ScreenFn): void {
  screens.set(name, fn);
}

export function currentScreen(): Mounted | null {
  return current;
}

const STEPS = ["Apple ID", "iPhone", "Выбор", "Готово"];

/** Устройство, на которое пойдёт установка. */
export function targetPhone(): PhoneDto | undefined {
  return state.phones.find((p) => p.target);
}

/** Ставим на iPhone: строки «только для iPad» не выбрать. Без телефона и для iPad — можно. */
export function targetIsIphone(): boolean {
  return installsToIphone(state.phones);
}

/** Обработчик клика для async-функции: ошибка не теряется молча. */
export function safe<E extends Event>(fn: (e: E) => Promise<unknown>): (e: E) => void {
  return (e) => void fn(e).catch((err) => console.error(err));
}

/** Кнопка «Открыть папку с копиями» и место для ошибки под ней. */
export function openLibraryButton(cls = "link", label = "Открыть папку с копиями"): HTMLElement {
  return openFolderButton("open_library", label, cls);
}

/** «Открыть журнал»: папка журнала для поддержки. Есть всегда, и без входа. */
export function openLogButton(cls = "link"): HTMLElement {
  return openFolderButton("open_log", "Открыть журнал", cls);
}

/** Кнопка, которая просит Rust открыть папку (`cmd`), и место для ошибки под ней. */
function openFolderButton(cmd: string, label: string, cls: string): HTMLElement {
  const msg = h("p", { class: "error", attrs: { role: "alert", "aria-live": "polite" } });
  msg.hidden = true;
  const btn = h("button", {
    class: cls,
    text: label,
    attrs: { type: "button" },
    on: {
      click: safe(async () => {
        msg.hidden = true;
        try {
          await call(cmd);
        } catch (e) {
          msg.textContent = errorText(asUiError(e));
          msg.hidden = false;
        }
      }),
    },
  });
  return h("div", { class: "openlib" }, btn, msg);
}

/** Своё содержимое экрана в левой колонке (между шагами и «Все копии»); сбрасывается при `go`. */
let sidebarExtra: HTMLElement | null = null;

export function setSidebarExtra(el: HTMLElement | null): void {
  sidebarExtra = el;
}

function sidebar(screen: Screen): HTMLElement {
  const idx = stepIndex(screen);
  // вернуться можно на любой доступный шаг: вход и телефон — всегда, «Выбор» — с входом,
  // «Готово» — когда есть задания; текущий шаг и недоступные остаются надписями.
  // Первое предупреждение не обходим и через шаги.
  const items = STEPS.map((label, i) => {
    const cls = idx < 0 ? "" : i < idx ? "done" : i === idx ? "now" : "";
    const on = screen !== "warning" && i !== idx && stepAvailable(i, { loggedIn: !!state.account, jobs: state.jobs.size });
    const content = on
      ? h("button", { class: "step-link", text: label, attrs: { type: "button" }, on: { click: () => go(stepScreen(i)) } })
      : label;
    return h("li", { class: `${cls}${on ? " go" : ""}`, attrs: i === idx ? { "aria-current": "step" } : {} }, content);
  });
  // «Все копии» — всегда, и без входа
  const copies = !showCopiesLink(screen)
    ? null
    : h("button", {
    class: screen === "copies" ? "copies-link now" : "copies-link",
    text: "Все копии",
    attrs: { type: "button", "aria-current": screen === "copies" ? "page" : undefined },
    on: {
      click: () => {
        if (screen === "copies") return;
        state.beforeCopies = screen;
        go("copies");
      },
    },
  });
  const foot = h(
    "div",
    { class: "foot" },
    state.account ? h("div", { text: state.account.email }) : null,
    state.account ? openLibraryButton() : null,
    openLogButton(),
    state.update ? h("div", { class: "update", text: `Есть новая версия ${state.update}` }) : null,
    state.keychainNote ? h("div", { class: "update", text: state.keychainNote, attrs: { role: "status" } }) : null,
    pendingNote(state.pendingLinks.length) ? h("div", { class: "update", text: pendingNote(state.pendingLinks.length)!, attrs: { role: "status" } }) : null,
    state.dropNote ? h("div", { class: "update", text: state.dropNote, attrs: { role: "status" } }) : null,
  );
  return h("nav", { class: "steps" }, h("div", { class: "brand" }, "Вернуть", h("br"), "приложения"), h("ol", {}, ...items), sidebarExtra, copies, foot);
}

/** Первый экран после запуска: список Apple ID, а если он пуст — сразу вход. */
export async function startScreen(): Promise<Screen> {
  try {
    const list = await call<AccountEntry[]>("list_accounts");
    return list.length ? "accounts" : "login";
  } catch {
    return "login";
  }
}

export function go_if_current(token: NavigationToken, screen: Screen): boolean {
  if (token.generation !== navigationGeneration) return false;
  go(screen);
  return true;
}

export function go(screen: Screen): void {
  navigationGeneration++;
  current?.leave?.();
  state.screen = screen;
  const fn = screens.get(screen);
  if (!fn) throw new Error(`no screen ${screen}`);
  sidebarExtra = null;
  current = fn();
  const root = document.getElementById("app")!;
  root.replaceChildren(h("div", { class: "win" }, sidebar(screen), current.el));
  // Фокус на поле с autofocus, иначе на заголовок: экранный диктор начнёт с нового экрана.
  const target = current.el.querySelector<HTMLElement>("[autofocus]") ?? current.el.querySelector<HTMLElement>("h2");
  if (target?.tagName === "H2") target.setAttribute("tabindex", "-1");
  target?.focus();
}

/** Перерисовать только левую колонку (появился аккаунт или новая версия). */
export function refreshSidebar(): void {
  const old = document.querySelector(".steps");
  // содержимое экрана переезжает в новую колонку: перенос снимает фокус — вернуть его туда же.
  // Фокус был на шаге или «Все копии» — на кнопку в том же месте новой колонки.
  const active = document.activeElement;
  const keep = active instanceof HTMLElement && sidebarExtra?.contains(active) ? active : null;
  let btnIdx = -1;
  if (!keep && active instanceof HTMLElement && active.tagName === "BUTTON" && old?.contains(active)) {
    btnIdx = [...old.querySelectorAll("button")].indexOf(active as HTMLButtonElement);
  }
  const fresh = sidebar(state.screen);
  old?.replaceWith(fresh);
  if (keep) keep.focus();
  else if (btnIdx >= 0) (fresh.querySelectorAll("button")[btnIdx] as HTMLButtonElement | undefined)?.focus();
}

/** Ошибка из Rust или что-то неожиданное → UiError с понятным текстом. */
export function asUiError(e: unknown): UiError {
  if (e && typeof e === "object" && "text" in e && typeof (e as UiError).text === "string") return e as UiError;
  console.error(e);
  return { code: "unknown", text: "Что-то пошло не так. Попробуйте ещё раз.", retryable: false };
}

export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (e) {
    throw asUiError(e);
  }
}
