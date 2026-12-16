import { asUiError, call, go, go_if_current, navigationToken, refreshSidebar, register, safe, setSidebarExtra, state, targetIsIphone, targetPhone, type Job } from "../app";
import { homeIconPicker, type HomeIcon } from "./homeicons";
import { h } from "../dom";
import { resumeBanner } from "./resume";
import { batchText, dropMessages, mergePending, runBatch } from "../drop";
import { HELP_STEPS, HISTORY_NOTE, LINK_NOTE, type HelpAction } from "../help";
import { purchasesProgressText, errorText, RELOGIN_NOTE } from "../labels";
import {
  addLinkRow,
  applyOwned,
  applyOwnedRow,
  barState,
  BRAND_FILTERS,
  canSelect,
  dropStoreRows,
  formatPurchasedDate,
  replaceStoreRows,
  storeTerm,
  searchId,
  chipCounts,
  chipList,
  emptySearchText,
  matchesQuery,
  groupPick,
  iconFor,
  idleRowsForAutoCheck,
  initialOwned,
  isLight,
  isRawAppId,
  looksLikeLink,
  mergePurchases,
  needsRelogin,
  NO_PHONE_HINT,
  purchasesForSource,
  replacePhoneRows,
  sourceChoices,
  OTHER_ID_LOGIN_NOTE,
  SOURCE_HINT,
  HIDDEN_PURCHASES_HINT,
  rovingIndex,
  hiddenCount,
  selectionLabel,
  selectionSummary,
  ownedCell,
  phoneCell,
  subLine,
  rowA11y,
  sizeText,
  visibleGroups,
  visibleChecks,
  isNewRow,
  type Chip,
  type FilterOpts,
  type GroupKey,
  type CellTone,
  type OwnedMap,
} from "../rows";
import type { AccountHistoryDto, DropDto, FoundVersionDto, HistoryOutcome, HistoryProgress, InstalledDto, OwnedEvent, PrivacyImportDto, PurchasesProgress, RowDto, RowsDto, RunDto, SourceRowsDto, UiError, VersionDto, VersionsDto } from "../types";
import { canPickVersion, findOffered, foundMessage, recheckFrom, splitStart, startVersions, tooOldNote, versionLabel, waitText } from "../versions";
import { HISTORY_HINT, HISTORY_STEPS, historyProgressText, historyResultText, keptHistory, mergeHistoryRows, rememberHistory, takeHistoryForAccount } from "../history";

/** Значок: буква на цвете; `img` — иконка App Store поверх буквы (не загрузилась — снова буква). */
export function appIcon(r: RowDto, img?: HTMLImageElement | null): HTMLElement {
  const { letter, color } = iconFor(r);
  const cls = ["ico", [...letter].length > 2 ? "tight" : "", isLight(color) ? "light" : ""].filter(Boolean).join(" ");
  const ico = h("span", { class: cls, text: letter, style: { background: color }, attrs: { "aria-hidden": "true" } });
  if (img) ico.append(img);
  return ico;
}

/** `img` иконки; не загрузилась — убирается сам, `failed` — забыть адрес. */
function iconImgEl(url: string, failed: () => void): HTMLImageElement {
  const img = h("img", { attrs: { src: url, alt: "", loading: "lazy", referrerpolicy: "no-referrer" } });
  img.addEventListener("error", () => {
    img.remove();
    failed();
  });
  return img;
}

/** Телефон в карточке боковой панели. */
function sidePhoneIcon(): SVGSVGElement {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  for (const [k, v] of Object.entries({ width: "30", height: "30", viewBox: "0 0 24 24", fill: "none", stroke: "#cfe0dd", "stroke-width": "1.5", "stroke-linecap": "round", "aria-hidden": "true" }))
    svg.setAttribute(k, v);
  const body = document.createElementNS(ns, "rect");
  for (const [k, v] of Object.entries({ x: "6.5", y: "2.5", width: "11", height: "19", rx: "2.5" })) body.setAttribute(k, v);
  const p = document.createElementNS(ns, "path");
  p.setAttribute("d", "M10.5 18.5h3");
  svg.append(body, p);
  return svg;
}

/** Заголовок разделов в боковой панели. */
const SECTION_TITLE: Record<Chip, string> = {
  available: "Приложения",
  removed: "Приложения",
  history: "Приложения",
  phone: "Приложения",
  all: "Приложения",
};

function searchIcon(): SVGSVGElement {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  for (const [k, v] of Object.entries({ width: "17", height: "17", viewBox: "0 0 24 24", fill: "none", stroke: "#5e7472", "stroke-width": "2.2", "stroke-linecap": "round", "aria-hidden": "true" }))
    svg.setAttribute(k, v);
  const c = document.createElementNS(ns, "circle");
  for (const [k, v] of Object.entries({ cx: "11", cy: "11", r: "7" })) c.setAttribute(k, v);
  const p = document.createElementNS(ns, "path");
  p.setAttribute("d", "m20 20-3.5-3.5");
  svg.append(c, p);
  return svg;
}

register("choose", () => {
  const mounted = navigationToken();
  const accountGeneration = state.account_generation;
  let rows: RowDto[] = [];
  let owned: OwnedMap = new Map();
  // «Назад» на шаг iPhone и обратно не сбрасывает галочки. Сама программа ничего не отмечает:
  // что вернуть, человек выбирает сам.
  const saved = state.choice;
  const selected = new Set<number>(saved?.selected);
  let started = false;
  let reviewing = false;
  let searchRevision = 0;
  let query = "";
  let selectedBrand: string | null = null;
  let onlyRemoved = false;
  let onlyUpdates = false;
  let onlyOffloaded = false;
  let historySort: "date" | "name" = "date";
  let historyRows: RowDto[] = [];
  let historyIds = new Set<number>();
  let pendingHistoryOutcome: HistoryOutcome | null = null;
  let purchaseIds: Set<number> | null = null;
  const pageSize = 60;
  const limits = new Map<GroupKey, number>();
  function indexHistory(entries: RowDto[]) {
    historyRows = mergeHistoryRows(historyRows, entries);
    historyIds = new Set(historyRows.map((row) => row.track_id));
    syncHistoryControls();
  }
  function withSaved(base: RowDto[]) {
    return mergeHistoryRows(base, historyRows);
  }
  let chip: Chip = "available";
  let loaded = false;
  /** Покупки ещё грузятся; `progress` — последняя страница. */
  let purchasesLoading = true;
  let progress: PurchasesProgress | null = null;
  let dto: RowsDto | null = null;
  let installedError: UiError | null = null;
  /** Колонка «На iPhone»: телефон выбран и список с него прочитан. */
  let withPhone = false;
  /** Телефон-источник группы «С этого iPhone» (Rust: `source_udid`); меняет `set_source_phone`. */
  let sourceUdid: string | null = null;
  /** Источник, выбранный человеком; `null` — выбирает Rust. События покупок для другого источника перестраиваются. */
  let chosenSource: string | null = null;
  /** Номер последнего `set_source_phone`: ответ на прежний запрос не берём. */
  let sourceReq = 0;
  let sourceBusy = false;
  let sourceError: string | null = null;
  /** Поиск «В App Store»: идёт, не ответил или тихо. Номер запроса — ответ на прежний не берём. */
  let storeStatus: "idle" | "loading" | "error" = "idle";
  let storeReq = 0;
  /** Запрос, на который App Store уже ответил: пустая группа — «ничего не нашлось», а не сбой. */
  let storeAnswered: string | null = null;
  let storeTimer: ReturnType<typeof setTimeout> | undefined;
  const storeCache = new Map<string, RowDto[]>();
  /** Строки, кликнутые в статусе `idle`/`retry`: при `owned = true` отмечаются автоматически. */
  const autoSelect = new Set<number>();
  let autoCheckTimer: ReturnType<typeof setTimeout> | undefined;
  /** Видимые строки, что ждут проверки прав (`owned_visible`): дебаунс 300 мс, без повторов. */
  let visibleTimer: ReturnType<typeof setTimeout> | undefined;
  let visibleSent = "";
  /** Идёт добавление по ссылкам (поле или перетаскивание): следующие ждут в `state.pendingLinks`. */
  let linkBusy = false;
  /** «Отменить» пачку номеров; `left` — ушли с «Выбора»: пачка тоже останавливается. */
  let batchStop = false;
  let left = false;
  const cancelBtn = h("button", { class: "link", text: "Отменить", attrs: { type: "button" }, on: { click: () => (batchStop = true) } });
  cancelBtn.hidden = true;
  /** Подключённые телефоны (udid через запятую): выбор источника перерисовывается, только когда они меняются. */
  let phonesKey = state.phones.map((p) => p.udid).join(",");
  // «Только для iPad» зависит от устройства, на которое ставим, а не от «Дальше»
  const toIphone = () => targetIsIphone();

  /** Строки на экране по trackId и кнопки «Выбрать все в группе»: выбор меняется на месте. */
  const tiles = new Map<number, HTMLButtonElement>();
  /** «Другая версия…» под строками: видна у выбранных строк, которые скачиваются по номеру. */
  const versionLinks = new Map<number, HTMLButtonElement>();
  /** Открытые списки версий по trackId: переживают перерисовку списка. */
  /** «Найти подходящую версию» под несовместимыми строками: видна и без выбора. */
  const findLinks = new Map<number, HTMLButtonElement>();
  /** `waitUntil` — пауза после 429 (мс, `Date.now()`): кнопки к Apple скрыты, идёт обратный отсчёт. */
  type Panel = { loading: boolean; versions: VersionDto[]; more: boolean; error: string | null; found: string | null; waitUntil: number | null; listed: boolean; choice_revision: number };
  const waitTimers = new Map<number, ReturnType<typeof setInterval>>();
  const panels = new Map<number, Panel>();
  const panelEls = new Map<number, HTMLElement>();
  /** iOS телефона-цели, если ставим на iPhone: «Нужна iOS X, на iPhone Y». */
  const phoneIos = () => (toIphone() ? (targetPhone()?.ios_version ?? null) : null);
  const groupLinks: { key: GroupKey; rows: RowDto[]; btn: HTMLButtonElement }[] = [];
  /** `owned` заменяет объекты строк: групповое действие берёт текущие объекты по id, не снимок рендера. */
  function currentGroupRows(snapshot: RowDto[]): RowDto[] {
    const byId = new Map(rows.map((r) => [r.track_id, r]));
    return snapshot.map((r) => byId.get(r.track_id)).filter((r): r is RowDto => r !== undefined);
  }
  /** Строки «Загружаем покупки: страница N из M» на экране: прогресс меняет только их текст. */
  const progressEls: HTMLElement[] = [];
  const progressEl = () => {
    const p = h("p", { class: "loading" }, h("span", { text: purchasesProgressText(progress) }), h("span", { class: "spin", attrs: { "aria-hidden": "true" } }));
    progressEls.push(p);
    return p;
  };

  // в живой области только короткий итог: весь список на каждую букву диктор не читает
  const list = h("div", { class: "scroll tiles-list" });
  const inspector = h("aside", { class: "inspector", attrs: { "aria-label": "О приложении", tabindex: "-1" } });
  // фокус на строке (Tab, стрелки, возврат фокуса) — она и в карточке
  list.addEventListener("focusin", (e) => {
    const t = (e.target as HTMLElement | null)?.closest?.<HTMLElement>(".tile");
    if (t?.dataset.id) setCurrent(Number(t.dataset.id));
  });
  // стрелки вверх/вниз, Home/End — между строками таблицы (видимыми сейчас)
  list.addEventListener("keydown", (e: KeyboardEvent) => {
    const t = e.target as HTMLElement | null;
    if (!t?.classList.contains("tile") || e.altKey || e.metaKey || e.ctrlKey || e.shiftKey) return;
    const all = [...list.querySelectorAll<HTMLElement>(".tile")];
    const i = all.length ? rovingIndex(e.key, all.indexOf(t), all.length) : null;
    if (i === null || e.key === "ArrowLeft" || e.key === "ArrowRight") return;
    e.preventDefault();
    all[i].focus();
    all[i].scrollIntoView({ block: "nearest" });
  });
  const found = h("span", { class: "found", attrs: { role: "status" } });
  // боковая панель: карточка телефона и разделы (бывшие чипсы)
  const phoneCard = h("div", { class: "side-phone" });
  const chips = h("div", { class: "sections", attrs: { role: "toolbar", "aria-label": "Разделы", "aria-orientation": "vertical" } });
  chips.addEventListener("keydown", (e: KeyboardEvent) => {
    const all = [...chips.querySelectorAll<HTMLButtonElement>(".sec-btn")];
    const i = rovingIndex(e.key, all.indexOf(document.activeElement as HTMLButtonElement), all.length);
    if (i === null || !all.length) return;
    e.preventDefault();
    for (const b of all) b.tabIndex = -1;
    all[i].tabIndex = 0;
    all[i].focus();
  });
  setSidebarExtra(h("div", { class: "side-choose" }, phoneCard, chips));

  /** Карточка телефона-цели: имя и iOS; «подключён» — только когда список с него прочитан (`withPhone`):
   * продолжили без iPhone или чтение не удалось — имя и iOS без «подключён». Без телефона — «iPhone не подключён». */
  function renderPhoneCard() {
    const p = targetPhone();
    phoneCard.classList.toggle("off", !p || !withPhone);
    phoneCard.replaceChildren(
      sidePhoneIcon(),
      h(
        "div",
        { class: "sp-t" },
        h("b", { text: p ? p.name : "iPhone не подключён" }),
        p ? h("span", { class: "sp-ios" }, withPhone ? h("i", { attrs: { "aria-hidden": "true" } }) : null, withPhone ? `iOS ${p.ios_version} · подключён` : `iOS ${p.ios_version}`) : null,
      ),
    );
  }
  renderPhoneCard();

  function filterOpts(): FilterOpts {
    return {
      withPhone,
      historyIds,
      onlyRemoved: chip === "removed" ? false : onlyRemoved,
      onlyMissingPurchases: chip === "history" ? onlyMissing.checked : false,
      purchaseIds,
      onlyUpdates: chip === "phone" ? onlyUpdates : false,
      onlyOffloaded: chip === "phone" ? onlyOffloaded : false,
      brand: chip === "phone" ? null : selectedBrand,
      historySort,
      owned,
    };
  }

  function currentCheckingIds(): number[] {
    return [...owned].filter(([, s]) => s.kind === "checking").map(([k]) => k);
  }

  function checkSingle(id: number, selectOnYes = true) {
    if (left || accountGeneration !== state.account_generation) return;
    if (selectOnYes) autoSelect.add(id);
    owned = new Map(owned).set(id, { kind: "checking" });
    renderTile(id);
    syncSelection();
    const ids = currentCheckingIds();
    void call("check_owned", { trackIds: ids, recheck: false }).catch(() => undefined);
  }

  const search = h("input", {
    class: "input",
    attrs: {
      type: "search",
      placeholder: "Название, банк, Bundle ID или ссылка App Store",
      "aria-label": "Поиск приложений",
      title: "Ищет по названиям, прежним именам, разработчику, Bundle ID и даже в ошибочной раскладке",
      autocomplete: "off",
      spellcheck: "false",
    },
    on: {
      input: () => {
        searchRevision++;
        setIconStatus("");
        query = search.value;
        const trimmed = query.trim();
        searchLinkBtn.hidden = !looksLikeLink(trimmed);
        searchLinkBtn.textContent = isRawAppId(trimmed) ? "Проверить ID" : "Добавить по ссылке";
        limits.clear();
        scheduleStore();
        renderChips();
        renderList();
      },
      keydown: (e: KeyboardEvent) => {
        if (e.key === "Enter" && looksLikeLink(search.value)) {
          e.preventDefault();
          void addFromSearch();
        }
      },
    },
  });
  const searchLinkBtn = h("button", {
    class: "btn ghost small search-add-btn",
    text: "Добавить по ссылке",
    attrs: { type: "button" },
    on: { click: safe(addFromSearch) },
  });
  searchLinkBtn.hidden = true;

  const countEl = h("div", { class: "count", attrs: { "aria-live": "polite" } });
  const sizeEl = h("small", { class: "selsize" });
  const clearBtn = h("button", { class: "link", text: "Снять всё", attrs: { type: "button" }, on: { click: () => clearAll() } });
  const startBtn = h("button", { class: "btn go", attrs: { type: "button" }, on: { click: safe(() => start(false)) } });
  const onlyBtn = h("button", {
    class: "btn ghost",
    attrs: { type: "button", title: "Скачать копии в «Мои приложения», не ставя на телефон" },
    on: { click: safe(() => start(true)) },
  });
  const barHint = h("p", { class: "note bar-hint" });

  const linkInput = h("input", {
    class: "input",
    attrs: { type: "text", inputmode: "url", "aria-label": "Ссылка App Store", placeholder: "https://apps.apple.com/ru/app/…/id123456789", spellcheck: "false" },
  });
  const linkBtn = h("button", { class: "btn ghost small", text: "Добавить", attrs: { type: "submit" } });
  const linkMsg = h("p", { class: "error", attrs: { role: "alert", "aria-live": "polite" } });
  linkMsg.hidden = true;
  const linkForm = h(
    "form",
    { class: "find-link-form", attrs: { novalidate: true, "aria-label": "Добавить по ссылке App Store" }, on: { submit: safe(addLink) } },
    h("span", { class: "note", text: LINK_NOTE }),
    h("div", { class: "addlink" }, linkInput, linkBtn),
    linkMsg,
  );

  const dropMsg = h("p", { class: "note drop-msg", attrs: { role: "status", "aria-live": "polite" } });
  dropMsg.hidden = true;
  const tips = h(
    "ul",
    { class: "tips", attrs: { id: "find-tips" } },
    ...HELP_STEPS.slice(1).map((st) =>
      h(
        "li",
        {},
        h("b", { text: st.title }),
        h("span", { text: ` ${st.text}` }),
        st.action ? h("button", { class: "link", text: st.action.label, attrs: { type: "button" }, on: { click: safe(() => helpGo(st.action!)) } }) : null,
      ),
    ),
  );

  async function helpGo(a: HelpAction) {
    if (a.kind === "accounts") return go("accounts");
    if (a.kind === "phone") return go("phone");
    if (!purchasesLoading) { closeFind(); await loadPurchases(); }
  }

  // «Найти всё, что вы скачивали»: окно Apple, вход — сам человек; сюда приходят только номера и названия.
  // Сначала три шага (что будет), потом окно; пока оно открыто — «Найдено N…», после — итог.
  type HistoryPhase = "idle" | "explain" | "open";
  let historyPhase: HistoryPhase = "idle";
  let historyFastBusy = false;
  /** Итог захода истории — плашкой сверху списка (строка под блоком внизу, её не видно). */
  let historyNote: { text: string; error: boolean; show: boolean } | null = null;
  const historyFastBtn = h("button", {
    class: "btn small",
    text: "Загрузить быстро",
    attrs: { type: "button", title: "Напрямую забирает полную историю покупок по годам без повторного входа" },
    on: { click: safe(() => fetchAccountHistory(false)) },
  });
  const historyBtn = h("button", {
    class: "btn ghost small",
    text: "Через страницу Apple",
    attrs: { type: "button", "aria-controls": "history-steps" },
    on: { click: () => setHistoryPhase("explain") },
  });
  const historyFullBtn = h("button", {
    class: "link",
    text: "Обновить с 2008",
    attrs: { type: "button", title: "Перепроверить все годы начиная с 2008 года" },
    on: { click: safe(() => fetchAccountHistory(true)) },
  });
  historyFullBtn.hidden = true;
  const historyOpenBtn = h("button", { class: "btn small", text: "Открыть страницу Apple", attrs: { type: "button" }, on: { click: safe(openHistory) } });
  const historyCancel = h("button", { class: "link", text: "Отмена", attrs: { type: "button" }, on: { click: () => setHistoryPhase("idle", true) } });
  const historyActions = h("div", { class: "hx-actions" }, historyOpenBtn, historyCancel);
  const historySteps = h(
    "div",
    { class: "hx", attrs: { id: "history-steps" } },
    h("ol", { class: "hx-steps" }, ...HISTORY_STEPS.map((t) => h("li", { text: t }))),
    h("p", { class: "note hx-safe", text: "Пароль вводится на странице Apple — программа его не видит и не хранит." }),
    historyActions,
  );
  historySteps.hidden = true;
  const historyMsg = h("p", { class: "note hx-msg", attrs: { role: "status", "aria-live": "polite" } });
  historyMsg.hidden = true;
  const findHead = h("h3", { text: "Где ещё искать?", attrs: { tabindex: "-1", id: "missing-title" } });
  const savedShortcut = h("button", { class: "btn ghost small", text: "Открыть сохранённую", attrs: { type: "button" }, on: { click: showHistoryGroup } });
  const iconsBtn = h("button", { class: "btn ghost small", text: "Значки с iPhone", attrs: { type: "button" }, on: { click: safe(() => iconsDialog.open()) } });
  const switchId = h("button", {
    class: "link",
    text: "Войти в другой Apple ID",
    attrs: { type: "button", title: "Список Apple ID: сохранённый вход подставится без пароля" },
    on: {
      // список Apple ID: сохранённый вход подставится без пароля; при смене аккаунта галочки сбросятся
      click: () => go("accounts"),
    },
  });
  const historyCard = h(
    "div",
    { class: "find-card" },
    h("div", { class: "fc-head" }, h("div", { class: "fm-text" }, h("b", { text: "1. История покупок Apple ID" }), h("span", { class: "note", text: HISTORY_NOTE })), h("div", { class: "fc-acts" }, savedShortcut, historyFastBtn, historyBtn, historyFullBtn)),
    historySteps,
    historyMsg,
  );
  function syncHistoryControls() {
    historyFullBtn.hidden = historyIds.size === 0;
  }
  const privacyBtn = h("button", { class: "btn ghost small", text: "Выбрать CSV или ZIP", attrs: { type: "button" }, on: { click: safe(importPrivacyFile) } });
  const privacyMsg = h("p", { class: "note hx-msg", attrs: { role: "status", "aria-live": "polite" } });
  privacyMsg.hidden = true;
  const privacyCard = h(
    "div",
    { class: "find-card" },
    h(
      "div",
      { class: "fc-head" },
      h(
        "div",
        { class: "fm-text" },
        h("b", { text: "4. Выгрузка Apple Privacy (CSV / ZIP)" }),
        h("span", { class: "note", text: "privacy.apple.com → Данные Apple Media Services → Store Free Transaction History.csv: все приложения аккаунта с 2008 года." }),
      ),
      h("div", { class: "fc-acts" }, privacyBtn),
    ),
    privacyMsg,
  );
  const findMore = h(
    "section",
    { class: "findmore scroll", attrs: { id: "missing-app", "aria-labelledby": "missing-title" } },
    h("div", { class: "workflow-line" }, findHead, h("button", { class: "link", text: "К поиску", attrs: { type: "button" }, on: { click: () => closeFind() } })),
    h(
      "div",
      { class: "find-cards" },
      historyCard,
      h(
        "div",
        { class: "find-card" },
        h("div", { class: "fc-head" }, h("div", { class: "fm-text" }, h("b", { text: "2. Значки с экрана «Домой»" }), h("span", { class: "note", text: "Если приложение осталось на iPhone (даже выгруженным с облачком), найдём его по значку." })), h("div", { class: "fc-acts" }, iconsBtn)),
      ),
      h(
        "div",
        { class: "find-card" },
        h("b", { text: "3. Ссылка, скрытые покупки или другой Apple ID" }),
        linkForm,
        h(
          "div",
          { class: "find-alt-links" },
          h("span", { class: "note", text: HELP_STEPS[0].text }),
          h("button", { class: "btn ghost small", text: "Обновить покупки", attrs: { type: "button" }, on: { click: safe(() => helpGo({ kind: "refresh", label: "Обновить покупки" })) } }),
          switchId,
        ),
        h(
          "details",
          { class: "find-alternative" },
          h("summary", { text: "Ещё подсказки (семейный доступ, старый iPhone)" }),
          tips,
        ),
      ),
      privacyCard,
    ),
  );
  findMore.hidden = true;
  function openFind() {
    setIconStatus("");
    findMore.hidden = false;
    main.hidden = chips.hidden = searchTools.hidden = iconStatus.hidden = true;
    heading.textContent = "Поиск пропавшего приложения";
    footer.hidden = true;
    findHead.focus();
    findMore.scrollTop = 0;
  }
  function closeFind() {
    findMore.hidden = true;
    main.hidden = searchTools.hidden = reviewing;
    searchBox.hidden = reviewing;
    iconStatus.hidden = reviewing;
    footer.hidden = false;
    heading.textContent = reviewing ? "К восстановлению" : "Приложения";
    chips.hidden = reviewing;
    review.hidden = !reviewing;
    if (!reviewing) findLink.focus();
  }
  const findLink = h("button", {
    class: "btn missing-action",
    text: "Где ещё искать?",
    attrs: { type: "button", "aria-controls": "missing-app" },
    on: { click: openFind },
  });

  function setHistoryPhase(phase: HistoryPhase, focus = false) {
    historyPhase = phase;
    historySteps.hidden = phase === "idle";
    historyBtn.hidden = phase !== "idle";
    historyCancel.hidden = phase !== "explain";
    historyOpenBtn.textContent = phase === "open" ? "Показать окно Apple" : "Открыть страницу Apple";
    // пока окно открыто, «Найдено N…» — рядом с кнопкой окна, иначе — строкой в карточке истории
    if (phase === "open") historyActions.append(historyMsg);
    else historyCard.append(historyMsg);
    if (phase === "explain") {
      historyMsg.hidden = true;
      historySteps.scrollIntoView({ block: "nearest" });
      historyOpenBtn.focus();
    }
    if (phase === "idle" && focus) historyBtn.focus();
  }

  /** Строка под историей: `busy` — со значком ожидания, `show` — кнопка «Показать» к группе. */
  function historyStatus(text: string, opts: { error?: boolean; busy?: boolean; show?: boolean } = {}) {
    historyMsg.className = opts.error ? "error hx-msg" : "note hx-msg";
    historyMsg.replaceChildren(h("span", { text }));
    if (opts.busy) historyMsg.append(h("span", { class: "spin", attrs: { "aria-hidden": "true" } }));
    if (opts.show)
      historyMsg.append(
        h("button", {
          class: "link",
          text: "Показать",
          attrs: { type: "button" },
          on: { click: showHistoryGroup },
        }),
      );
    historyMsg.hidden = false;
  }

  function privacyStatus(text: string, opts: { error?: boolean; show?: boolean } = {}) {
    privacyMsg.className = opts.error ? "error hx-msg" : "note hx-msg";
    privacyMsg.replaceChildren(h("span", { text }));
    if (opts.show) {
      privacyMsg.append(
        h("button", {
          class: "link",
          text: "Показать",
          attrs: { type: "button" },
          on: { click: showHistoryGroup },
        }),
      );
    }
    privacyMsg.hidden = false;
  }

  async function importPrivacyFile() {
    if (left || accountGeneration !== state.account_generation || privacyBtn.disabled) return;
    const prev = privacyBtn.textContent ?? "Выбрать CSV или ZIP";
    privacyBtn.disabled = true;
    privacyBtn.textContent = "Читаем файл…";
    try {
      const res = await call<PrivacyImportDto | null>("pick_privacy_history");
      if (left || accountGeneration !== state.account_generation || !res) return;
      if (res.found === 0) {
        const msg = "В выбранном файле не нашлось приложений iPhone. Нужен Store Free Transaction History.csv или .zip с privacy.apple.com.";
        privacyStatus(msg);
        if (findMore.hidden) {
          historyNote = { text: msg, error: false, show: false };
          renderList();
        }
        return;
      }
      const accountEmail = state.account?.email ?? null;
      const synthetic: HistoryOutcome = {
        rows: res.rows,
        found: res.found,
        error: null,
        account: accountEmail,
        epoch: 0,
      };
      if (accountEmail) state.history = rememberHistory(state.history, synthetic);
      applyHistoryOutcome(synthetic, false);
      privacyStatus(historyResultText(res.found, res.added), { show: res.found > 0 });
    } catch (e) {
      if (left || accountGeneration !== state.account_generation) return;
      const msg = errorText(asUiError(e));
      privacyStatus(msg, { error: true });
      if (findMore.hidden) {
        historyNote = { text: msg, error: true, show: false };
        renderList();
      }
    } finally {
      privacyBtn.disabled = false;
      privacyBtn.textContent = prev;
    }
  }

  async function fetchAccountHistory(full: boolean) {
    if (left || accountGeneration !== state.account_generation || historyFastBusy) return;
    historyFastBusy = true;
    historyNote = null;
    const prevFast = historyFastBtn.textContent ?? "Загрузить быстро";
    const prevFull = historyFullBtn.textContent ?? "Обновить с 2008";
    historyFastBtn.disabled = historyFullBtn.disabled = true;
    if (full) historyFullBtn.textContent = "Проверяем с 2008…";
    else historyFastBtn.textContent = "Загружаем…";
    historyStatus(full ? "Загружаем историю покупок с 2008 года…" : "Загружаем историю по годам…", { busy: true });
    try {
      const res = await call<AccountHistoryDto>("fetch_account_history", { full });
      if (left || accountGeneration !== state.account_generation) return;
      if (res.auth_fallback) {
        const fallbackMsg = "Apple попросил подтвердить вход на странице истории — откройте её ниже.";
        if (findMore.hidden) openFind();
        setHistoryPhase("explain");
        historyStatus(fallbackMsg);
        historyNote = { text: fallbackMsg, error: false, show: false };
        renderList();
        return;
      }
      if (res.found === 0) {
        const retryFull = !full && res.years_from > 2008
          ? [
              h("button", {
                class: "link",
                text: "Проверить с 2008 года",
                attrs: { type: "button" },
                on: { click: safe(() => fetchAccountHistory(true)) },
              }),
            ]
          : [];
        historyMsg.replaceChildren(
          h("span", { text: `За ${res.years_from}–${res.years_to} новых приложений не нашлось.` }),
          ...retryFull,
        );
        historyMsg.className = "note hx-msg";
        historyMsg.hidden = false;
        if (findMore.hidden) {
          historyNote = { text: `За ${res.years_from}–${res.years_to} новых приложений не нашлось.`, error: false, show: false };
          renderList();
        }
        return;
      }
      const accountEmail = state.account?.email ?? null;
      const synthetic: HistoryOutcome = {
        rows: res.rows,
        found: res.found,
        error: null,
        account: accountEmail,
        epoch: 0,
      };
      if (accountEmail) state.history = rememberHistory(state.history, synthetic);
      applyHistoryOutcome(synthetic, true);
      const yearsSpan = res.years_from === res.years_to ? `${res.years_to}` : `${res.years_from}–${res.years_to}`;
      const summary = `${historyResultText(res.found, res.added)} (${yearsSpan})`;
      historyStatus(summary, { show: res.found > 0 });
      historyNote = { text: summary, error: false, show: res.found > 0 };
      renderList();
    } catch (e) {
      if (left || accountGeneration !== state.account_generation) return;
      const msg = errorText(asUiError(e));
      historyStatus(msg, { error: true });
      if (findMore.hidden) {
        historyNote = { text: msg, error: true, show: false };
        renderList();
      }
    } finally {
      historyFastBusy = false;
      historyFastBtn.disabled = historyFullBtn.disabled = false;
      historyFastBtn.textContent = prevFast;
      historyFullBtn.textContent = prevFull;
    }
  }

  /** Переход к разделу «История Apple ID»: сброс поиска и фильтров, фокус в поиск. */
  function showHistoryGroup() {
    searchRevision++;
    closeFind();
    search.value = query = "";
    searchLinkBtn.hidden = true;
    selectedBrand = null;
    onlyRemoved = false;
    onlyMissing.checked = false;
    selectChip("history");
    search.focus();
  }

  async function openHistory() {
    const again = historyPhase === "open";
    historyNote = null;
    setHistoryPhase("open");
    if (!again) historyStatus(historyProgressText(0), { busy: true });
    try {
      // окно уже открыто — Rust только покажет его
      await call("open_history");
    } catch (e) {
      setHistoryPhase("idle");
      historyStatus(errorText(asUiError(e)), { error: true });
    }
  }

  function onHistoryProgress(p: HistoryProgress) {
    if (p.account !== undefined && (p.account?.trim().toLowerCase() ?? null) !== (state.account?.email.trim().toLowerCase() ?? null)) return;
    if (historyFastBusy) {
      historyStatus(`Загружаем историю по годам… найдено ${p.found}`, { busy: true });
      return;
    }
    if (historyPhase !== "open") setHistoryPhase("open");
    historyStatus(historyProgressText(p.found), { busy: true });
  }

  function applyHistoryOutcome(o: HistoryOutcome, showInHistoryCard = true) {
    const nextHistory = mergeHistoryRows(historyRows, o.rows);
    const t = takeHistoryForAccount(rows, owned, { ...o, rows: nextHistory }, state.account?.email ?? null);
    if (!t) return;
    historyRows = nextHistory;
    historyIds = new Set(historyRows.map((row) => row.track_id));
    syncHistoryControls();
    if (showInHistoryCard) {
      setHistoryPhase("idle");
      historyBtn.textContent = "Через страницу Apple";
    }
    rows = t.rows;
    owned = t.owned;
    const text = o.error ?? historyResultText(o.found, t.added.length);
    if (showInHistoryCard) historyStatus(text, { error: o.error !== null, show: o.found > 0 });
    historyNote = { text, error: o.error !== null, show: o.found > 0 };
    renderChips();
    renderList();
    // окно Apple закрылось само: итог должен быть виден сразу, сверху списка
    list.scrollTo({ top: 0 });
  }

  function onHistory(o: HistoryOutcome) {
    if (!loaded) {
      const nextHistory = mergeHistoryRows(historyRows, o.rows);
      const t = takeHistoryForAccount(rows, owned, { ...o, rows: nextHistory }, state.account?.email ?? null);
      if (!t) return;
      historyRows = nextHistory;
      historyIds = new Set(historyRows.map((row) => row.track_id));
      syncHistoryControls();
      pendingHistoryOutcome = o;
      setHistoryPhase("idle");
      historyBtn.textContent = "Через страницу Apple";
      return;
    }
    applyHistoryOutcome(o);
  }

  const selectable = (r: RowDto) => canSelect(r, owned.get(r.track_id), toIphone());

  function setSelected(id: number, on: boolean) {
    if (on) selected.add(id);
    else selected.delete(id);
  }

  /** Ячейка «На этом Apple ID» и строка под названием. */
  const cellOf = (r: RowDto) => ownedCell(r, owned.get(r.track_id), toIphone());
  const subOf = (r: RowDto) => subLine(r, owned.get(r.track_id), toIphone(), { phoneIos: phoneIos(), chosen: state.versions.get(r.track_id) ?? null });

  /** Иконки App Store по trackId (`app_icons`), только найденные: промахи не запоминаем — Rust сам
   * помнит ответы Apple и на известные пустые отвечает без сети. `iconsAsked` — номера в идущем вызове. */
  const icons = new Map<number, string>();
  const iconsAsked = new Set<number>();
  /** Узлы `img` по месту («row»/«big») и trackId: перерисовка переносит тот же узел — без мигания. */
  const imgs = new Map<string, HTMLImageElement>();
  function iconImg(id: number, slot: "row" | "big"): HTMLImageElement | null {
    const url = icons.get(id);
    if (!url) return null;
    const key = `${slot}:${id}`;
    let img = imgs.get(key);
    if (!img) {
      img = iconImgEl(url, () => {
        imgs.delete(key);
        // адрес не грузится — дальше буква, второй раз не спрашиваем
        icons.set(id, "");
      });
      imgs.set(key, img);
    }
    return img;
  }
  /** «На iPhone» или «На iPad» — куда ставим (заголовок колонки и карточка). */
  const deviceCol = () => (targetPhone()?.device_class === "iPad" ? "На iPad" : "На iPhone");
  /** Карточка справа: последняя строка, по которой кликнули или на которую перешёл фокус. */
  let curId: number | null = null;

  /** Строка таблицы: флажок · иконка, название и подстрока · Apple ID · iPhone · размер. */
  function tileEl(r: RowDto): HTMLButtonElement {
    const own = cellOf(r);
    const sub = subOf(r);
    const ph = phoneCell(r, withPhone);
    const enabled = selectable(r);
    const tile = h(
      "button",
      {
        class: r.track_id === curId ? "tile cur" : "tile",
        // tabindex явно: WebKit без него пропускает кнопки по Tab (macOS «Навигация с клавиатуры» выключена по умолчанию)
        attrs: { type: "button", tabindex: "0", title: [r.name, own.text, sub.text, sub.note].filter(Boolean).join(" · ") },
        on: {
          // Клик на `idle`/`retry` проверяет только эту строку на Apple ID; при успехе отмечает её.
          click: safe(async () => {
            setCurrent(r.track_id);
            if (own.tone === "idle" || own.tone === "retry") {
              checkSingle(r.track_id, true);
              return;
            }
            if (!selectable(r)) return;
            setSelected(r.track_id, !selected.has(r.track_id));
            syncSelection();
          }),
        },
      },
      h("span", { class: "tbox", attrs: { "aria-hidden": "true" } }),
      h(
        "span",
        { class: "c-app" },
        appIcon(r, iconImg(r.track_id, "row")),
        h(
          "span",
          { class: "tt" },
          h(
            "span",
            { class: "nm" },
            isNewRow(r, state.newIds) ? h("span", { class: "badge-new", text: "Новое" }) : null,
            r.offloaded ? h("span", { class: "badge-offloaded", text: "Сгружено ☁️" }) : null,
            r.name,
          ),
          h("span", { class: `sub ${sub.tone}`, text: sub.text }),
          chip !== "history" && r.source !== "history" && historyIds.has(r.track_id) ? h("span", { class: "history-origin", text: "Есть в истории Apple ID" }) : null,
          sub.note ? h("span", { class: "rnote", text: sub.note }) : null,
        ),
      ),
      ownEl(own),
      h("span", { class: "c-phone" }, h("span", { text: ph.have }), ph.newer ? h("span", { class: "up", text: `→ ${ph.newer}` }) : null),
      h("span", { class: "c-size", text: sizeText(r.size_bytes) }),
    );
    tile.dataset.id = String(r.track_id);
    applyA11y(tile, r, own, enabled);
    return tile;
  }

  /** Плашка «На этом Apple ID» по тону; пустой текст — пустая ячейка. */
  function ownEl(own: { text: string; tone: CellTone }): HTMLElement {
    return h(
      "span",
      { class: "c-own" },
      own.tone === "checking" ? h("span", { class: "spin", attrs: { "aria-hidden": "true" } }) : null,
      own.text ? h("span", { class: `pill ${own.tone}`, text: own.text }) : null,
    );
  }

  /** Строка группы «С этого iPhone» и её кнопки под ней: внутри кнопки-строки другие кнопки нельзя. */
  function phoneTile(r: RowDto, tile: HTMLButtonElement): HTMLElement {
    const msg = h("span", { class: "note", attrs: { role: "status" } });
    const report = h("button", {
      class: "link",
      text: "Сообщить в каталог",
      attrs: { type: "button", title: "Откроет на GitHub заявку с номером, названием и версией приложения" },
      on: {
        click: safe(async () => {
          msg.textContent = "";
          try {
            await call("report_to_catalog", { trackId: r.track_id, name: r.name, version: r.version, bundleId: r.bundle_id });
            msg.textContent = "Открыто в браузере";
          } catch (e) {
            msg.textContent = errorText(asUiError(e));
          }
        }),
      },
    });
    const login = r.other_account
      ? h("button", {
          class: "link",
          text: "Войти в этот Apple ID",
          attrs: { type: "button" },
          on: {
            click: () => {
              state.loginPrefill = null;
              state.addingAccount = true;
              state.loginNote = OTHER_ID_LOGIN_NOTE;
              go("login");
            },
          },
        })
      : null;
    return h("div", { class: "tilewrap" }, tile, h("div", { class: "tile-actions" }, login, report, msg));
  }

  /** Строка нового выпуска («Новое»): под ней «Открыть в App Store» — лицензию человек берёт сам. */
  function newTile(r: RowDto, tile: HTMLButtonElement): HTMLElement {
    const msg = h("span", { class: "note", attrs: { role: "status" } });
    const open = h("button", {
      class: "link",
      text: "Открыть в App Store",
      attrs: { type: "button", title: "Откроет страницу приложения в App Store: возьмите его там, потом программа сохранит копию" },
      on: {
        click: safe(async () => {
          msg.textContent = "";
          try {
            await call("open_in_store", { trackId: r.track_id });
            msg.textContent = "Открыто в браузере";
          } catch (e) {
            msg.textContent = errorText(asUiError(e));
          }
        }),
      },
    });
    return h("div", { class: "tilewrap" }, tile, h("div", { class: "tile-actions" }, open, msg));
  }

  /** «Телефон-источник» над группой: другой подключённый телефон, цель установки та же. */
  function sourcePicker(choices: { udid: string; label: string; selected: boolean }[]): HTMLElement {
    const select = h("select", { class: "input small", attrs: { "aria-label": "Телефон-источник" } });
    if (!choices.some((c) => c.selected)) select.append(h("option", { text: "—", attrs: { value: "", selected: true, disabled: true } }));
    for (const c of choices) select.append(h("option", { text: c.label, attrs: { value: c.udid, selected: c.selected } }));
    select.disabled = sourceBusy;
    select.addEventListener("change", safe(() => changeSource(select.value)));
    const parts: HTMLElement[] = [h("label", { class: "source" }, h("span", { text: "Телефон-источник" }), select)];
    if (sourceBusy) parts.push(h("span", { class: "spin", attrs: { "aria-hidden": "true" } }));
    const box = h("div", { class: "sourcebox" }, ...parts);
    if (sourceError) box.append(h("p", { class: "error", text: sourceError, attrs: { role: "alert" } }));
    return box;
  }

  async function changeSource(udid: string) {
    if (!udid || udid === sourceUdid) return;
    await loadSource(udid);
    list.querySelector<HTMLSelectElement>(".sourcebox select")?.focus();
  }

  /** Строки группы по источнику `udid`. Берётся только ответ на последний запрос и только для этого источника. */
  async function loadSource(udid: string) {
    if (left || accountGeneration !== state.account_generation) return;
    const req = ++sourceReq;
    chosenSource = udid;
    sourceBusy = true;
    sourceError = null;
    renderList();
    try {
      const res = await call<SourceRowsDto>("set_source_phone", { udid });
      if (left || req !== sourceReq || accountGeneration !== state.account_generation) return;
      if (res.source_udid !== udid) throw new Error("source mismatch");
      const incoming = res.rows;
      sourceUdid = udid;
      rows = withSaved(replacePhoneRows(rows, incoming));
      for (const r of incoming) if (!owned.has(r.track_id)) owned.set(r.track_id, initialOwned([r]).get(r.track_id)!);
    } catch (e) {
      if (left || req !== sourceReq || accountGeneration !== state.account_generation) return;
      sourceError = errorText(asUiError(e));
    }
    sourceBusy = false;
    renderChips();
    renderList();
  }

  /** Пауза 220 мс после ввода; повторный запрос из этой сессии берём из кэша мгновенно. */
  function scheduleStore() {
    clearTimeout(storeTimer);
    const term = chip === "history" ? null : storeTerm(query);
    storeReq++;
    if (term === null) {
      storeStatus = "idle";
      rows = dropStoreRows(rows, selected);
      return;
    }
    const cacheKey = term.trim().toLowerCase();
    const cached = storeCache.get(cacheKey);
    if (cached) {
      rows = replaceStoreRows(rows, cached, selected, term);
      storeAnswered = term;
      for (const r of rows) if (!owned.has(r.track_id)) owned.set(r.track_id, initialOwned([r]).get(r.track_id)!);
      storeStatus = "idle";
      return;
    }
    storeStatus = "loading";
    storeTimer = setTimeout(() => void searchStore(term), 220);
  }

  async function searchStore(term: string) {
    if (left || accountGeneration !== state.account_generation) return;
    const req = ++storeReq;
    try {
      const found = await call<RowDto[]>("search_store", { term: searchId(term) ?? term });
      if (left || req !== storeReq || accountGeneration !== state.account_generation) return;
      const cacheKey = term.trim().toLowerCase();
      if (storeCache.size >= 50) storeCache.delete(storeCache.keys().next().value!);
      storeCache.set(cacheKey, found);
      const bundles = new Map(found.filter((a) => a.bundle_id).map((a) => [a.track_id, a.bundle_id]));
      rows = replaceStoreRows(rows.map((r) => !r.bundle_id && bundles.has(r.track_id) ? { ...r, bundle_id: bundles.get(r.track_id)! } : r), found, selected, term);
      storeAnswered = term;
      for (const r of rows) if (!owned.has(r.track_id)) owned.set(r.track_id, initialOwned([r]).get(r.track_id)!);
      storeStatus = "idle";
    } catch {
      if (left || req !== storeReq || accountGeneration !== state.account_generation) return;
      storeStatus = "error";
    }
    if (!loaded) return;
    renderChips();
    renderList();
  }

  function applyA11y(tile: HTMLElement, r: RowDto, own: { text: string; tone: CellTone }, enabled: boolean) {
    const a = rowA11y(r.name, own, enabled, selected.has(r.track_id));
    if (a.pressed === null) tile.removeAttribute("aria-pressed");
    else tile.setAttribute("aria-pressed", a.pressed);
    if (a.disabled) tile.setAttribute("aria-disabled", "true");
    else tile.removeAttribute("aria-disabled");
    if (a.label) tile.setAttribute("aria-label", a.label);
    else tile.removeAttribute("aria-label");
  }

  /** Отметки, «Выбрать все в группе» и нижняя панель — без перестройки списка (фокус на месте). */
  function syncSelection() {
    const byId = new Map(rows.map((r) => [r.track_id, r]));
    for (const [id, tile] of tiles) {
      const r = byId.get(id);
      if (r) applyA11y(tile, r, cellOf(r), selectable(r));
    }
    for (const [id, link] of versionLinks) {
      const r = byId.get(id);
      link.hidden = !r || !versionOffered(r);
    }
    for (const [id, link] of findLinks) {
      const r = byId.get(id);
      link.hidden = !r || !findOffered(r, owned.get(id), phoneIos(), state.versions.get(id));
    }
    for (const g of groupLinks) {
      const pick = groupPick(currentGroupRows(g.rows), selectable, selected);
      g.btn.hidden = pick.ids.length === 0;
      const truncated = g.rows.length > (limits.get(g.key) ?? pageSize);
      g.btn.textContent = pick.allOn
        ? truncated
          ? `Снять в группе (${pick.ids.length})`
          : "Снять в группе"
        : truncated
          ? `Выбрать все (${pick.ids.length})`
          : "Выбрать все в группе";
    }
    renderBar();
    renderInspector();
  }

  /** Строка для карточки справа; подсветка — у неё одной. */
  function setCurrent(id: number) {
    if (curId === id) return;
    curId = id;
    for (const [tid, t] of tiles) t.classList.toggle("cur", tid === id);
    renderInspector();
  }

  /** У строки бывает «Другая версия…»: скачивается по номеру со своего Apple ID. */
  const versionRow = (r: RowDto) => r.track_id > 0 && !r.other_account && r.source !== "saved";
  /** «Другая версия…» видна (под строкой и в карточке): такая строка выбрана и версию можно выбрать. */
  const versionOffered = (r: RowDto) => versionRow(r) && selected.has(r.track_id) && canPickVersion(r, owned.get(r.track_id));

  /** Карточка справа (видна от 1180 px): иконка, название, подстрока, факты, «Другая версия…». */
  function renderInspector() {
    // строка, скрытая фильтром, в карточке не показывается: панель версий открылась бы невидимой
    const r = curId !== null && tiles.has(curId) ? rows.find((x) => x.track_id === curId) : undefined;
    const hadFocus = inspector.contains(document.activeElement);
    // кнопки в карточке больше нет — фокус на строку, иначе на саму карточку (не на body)
    const keepFocus = (btn: HTMLElement | null) => {
      if (!hadFocus) return;
      if (btn) btn.focus();
      else if (curId !== null && tiles.has(curId)) tiles.get(curId)!.focus();
      else inspector.focus();
    };
    if (!r) {
      inspector.replaceChildren(h("p", { class: "insp-empty", text: "Нажмите на приложение, чтобы увидеть подробности" }));
      keepFocus(null);
      return;
    }
    const own = cellOf(r);
    const sub = subOf(r);
    const ph = phoneCell(r, withPhone);
    const big = appIcon(r, iconImg(r.track_id, "big"));
    big.classList.add("big");
    const fact = (k: string, v: string) => [h("dt", { text: k }), h("dd", { text: v })];
    const purchased = formatPurchasedDate(r.purchased_at);
    const parts: HTMLElement[] = [
      h("div", { class: "insp-head" }, big, h("div", { class: "insp-t" }, h("h3", { text: r.name }), h("p", { class: `sub ${sub.tone}`, text: sub.text }))),
      h(
        "dl",
        { class: "insp-facts" },
        ...(r.aliases.length ? fact("Также известно как", r.aliases.join(", ")) : []),
        ...(r.seller ? fact("Разработчик", r.seller) : []),
        ...(purchased ? fact("История", purchased) : []),
        ...(historyIds.has(r.track_id) && !purchased ? fact("Источник", "История этого Apple ID") : []),
        ...fact("Apple ID", own.text || "—"),
        ...(r.available_version ? fact("Версия", r.available_version) : []),
        ...(withPhone ? fact(deviceCol(), ph.newer ? `${ph.have} → ${ph.newer}` : ph.have) : []),
        ...(r.size_bytes !== null ? fact("Размер", sizeText(r.size_bytes)) : []),
        ...(r.track_id > 0 ? fact("App Store ID", String(r.track_id)) : []),
        ...(r.bundle_id ? fact("Bundle ID", r.bundle_id) : []),
        ...(r.min_ios ? fact("Нужна iOS", r.min_ios) : []),
      ),
    ];
    if (sub.note) parts.push(h("p", { class: "note", text: sub.note }));
    if (own.tone === "idle" || own.tone === "retry") {
      parts.push(h("button", { class: "btn ghost small", text: "Проверить на Apple ID", attrs: { type: "button" }, on: { click: () => checkSingle(r.track_id, false) } }));
    }
    const ver = versionOffered(r) ? h("button", { class: "btn ghost small", text: "Другая версия…", attrs: { type: "button" }, on: { click: safe(() => openVersions(r)) } }) : null;
    if (ver) parts.push(ver);
    inspector.replaceChildren(...parts);
    // карточка перерисовывается на каждое событие: фокус с её кнопки не теряем
    keepFocus(ver);
  }

  /** Иконки для видимых строк без иконки: не больше 60 за раз, без фонового обхода всего каталога. */
  async function fetchIcons() {
    const ids = [...tiles.keys()].filter((id) => id > 0 && !icons.has(id) && !iconsAsked.has(id)).slice(0, 60);
    if (!ids.length) return;
    for (const id of ids) iconsAsked.add(id);
    let got: Record<string, string> = {};
    try {
      got = await call<Record<string, string>>("app_icons", { trackIds: ids });
    } catch {
      // молча: остаются буквы
    }
    for (const id of ids) {
      iconsAsked.delete(id);
      const url = got[String(id)];
      if (url) icons.set(id, url);
    }
    if (left) return;
    for (const id of ids) {
      const img = iconImg(id, "row");
      const ico = img ? tiles.get(id)?.querySelector(".ico") : null;
      if (img && ico && !ico.contains(img)) ico.append(img);
    }
    if (curId !== null && ids.includes(curId)) renderInspector();
  }

  function selectChip(next: Chip) {
    searchRevision++;
    setIconStatus("");
    chip = next;
    limits.clear();
    list.scrollTop = 0;
    scheduleStore();
    renderChips();
    renderList();
  }

  function renderChips() {
    const counts = chipCounts(rows, query, filterOpts());
    const keys = chipList(withPhone);
    if (!keys.some((c) => c.key === chip)) chip = "available";
    const focused = (document.activeElement as HTMLElement | null)?.dataset?.chip;
    const parts: HTMLElement[] = [];
    let group = h("div");
    let title = "";
    for (const c of keys) {
      if (SECTION_TITLE[c.key] !== title) {
        title = SECTION_TITLE[c.key];
        group = h("div", { class: "sec-group", attrs: { role: "group", "aria-label": title } }, h("div", { class: "sec-title", text: title, attrs: { "aria-hidden": "true" } }));
        parts.push(group);
      }
      const b = h(
        "button",
        {
          class: "sec-btn",
          attrs: { type: "button", "aria-pressed": String(c.key === chip) },
          on: { click: () => selectChip(c.key) },
        },
        h("span", { class: "sec-l", text: c.label }),
        h("span", { class: "n", text: String(counts[c.key]) }),
      );
      b.dataset.chip = c.key;
      b.tabIndex = c.key === chip ? 0 : -1;
      group.append(b);
    }
    chips.replaceChildren(...parts);
    if (focused) chips.querySelector<HTMLElement>(`[data-chip="${focused}"]`)?.focus();
  }

  /** Группа: заголовок (`head` — кнопки рядом с «Выбрать все в группе»), `extra` — под заголовком. */
  function groupSection(key: GroupKey, title: string, items: RowDto[], extra: HTMLElement[], head: HTMLElement[] = []): HTMLElement {
    const btn = h("button", { class: "link", attrs: { type: "button" } });
    btn.addEventListener("click", () => {
      const pick = groupPick(currentGroupRows(items), selectable, selected);
      for (const id of pick.ids) setSelected(id, !pick.allOn);
      syncSelection();
    });
    groupLinks.push({ key, rows: items, btn });
    const grid = h("div", { class: "trows" });
    const limit = limits.get(key) ?? pageSize;
    for (const r of items.slice(0, limit)) {
      const t = tileEl(r);
      tiles.set(r.track_id, t);
      const cell = r.source === "phone" ? phoneTile(r, t) : isNewRow(r, state.newIds) ? newTile(r, t) : t;
      grid.append(withVersionLink(r, cell));
      if (panels.has(r.track_id)) grid.append(panelEl(r));
    }
    const sec = h(
      "section",
      { class: "gsec", attrs: { "aria-label": title } },
      h("div", { class: "ghead" }, h("h3", {}, title, h("small", { text: String(items.length) })), h("div", { class: "gacts" }, ...head, btn)),
      ...extra,
      items.length ? grid : null,
    );
    if (items.length > limit) sec.append(h("button", { class: "more-results", text: "Показать ещё " + Math.min(pageSize, items.length - limit),
      attrs: { type: "button" },
      on: { click: () => {
        limits.set(key, limit + pageSize);
        renderList();
        tiles.get(items[limit].track_id)?.focus();
      } } }));
    sec.dataset.group = key;
    return sec;
  }

  function banners(): HTMLElement[] {
    const parts: HTMLElement[] = [];
    // обновившимся с 0.3.5: сохранённый вход мёртв на новом движке — один понятный баннер вместо ошибок в строках
    const relogin = needsRelogin(state.account?.email ?? null, dto?.purchases_error?.code ?? null, owned);
    if (installedError) parts.push(h("p", { class: "note", text: "Не удалось прочитать, что стоит на iPhone" }));
    const pe = dto?.purchases_error;
    if (pe && !(relogin && pe.code === "not_logged_in")) {
      const b = h("div", { class: "banner" }, h("span", { text: pe.text }));
      if (pe.code === "not_logged_in" || pe.code === "apple_changed_login") {
        b.append(h("button", { class: "btn ghost small", text: "Войти заново", attrs: { type: "button" }, on: { click: () => go("login") } }));
      } else {
        b.append(h("button", { class: "btn ghost small", text: "Загрузить снова", attrs: { type: "button" }, on: { click: safe(loadPurchases) } }));
      }
      parts.push(b);
    }
    if (dto?.ru_check_failed) parts.push(h("p", { class: "note", text: "Не удалось проверить российский App Store" }));
    if (historyNote) {
      const note = historyNote;
      const b = h("div", { class: note.error ? "banner bad" : "banner", attrs: { role: "status" } }, h("span", { text: note.text }));
      if (note.show) b.append(h("button", { class: "btn go small", text: "Показать", attrs: { type: "button" }, on: { click: showHistoryGroup } }));
      b.append(
        h("button", {
          class: "link",
          text: "Скрыть",
          attrs: { type: "button" },
          on: {
            click: () => {
              historyNote = null;
              renderList();
            },
          },
        }),
      );
      parts.unshift(b);
    }
    if (relogin) {
      parts.unshift(
        h(
          "div",
          { class: "banner", attrs: { role: "status" } },
          h("span", { text: RELOGIN_NOTE }),
          h("button", { class: "btn go small", text: "Войти заново", attrs: { type: "button" }, on: { click: () => go("login") } }),
        ),
      );
    }
    return parts;
  }

  /** «Другая версия…» под строкой (у строки-кнопки — своя обёртка: кнопку в кнопку нельзя). */
  function withVersionLink(r: RowDto, cell: HTMLElement): HTMLElement {
    if (!versionRow(r)) return cell;
    const link = h("button", {
      class: "link",
      text: "Другая версия…",
      attrs: { type: "button", title: `Выбрать, какую версию «${r.name}» скачать` },
      on: { click: safe(() => openVersions(r)) },
    });
    link.hidden = true;
    versionLinks.set(r.track_id, link);
    // последняя не запустится: сразу предложить ту, что запустится
    const find = h("button", {
      class: "link",
      text: "Найти подходящую версию",
      attrs: { type: "button", title: `Найти самую новую версию «${r.name}», которая запустится на этом iPhone` },
      on: { click: safe(() => openVersions(r, true)) },
    });
    find.hidden = true;
    findLinks.set(r.track_id, find);
    if (cell.classList.contains("tilewrap")) {
      cell.querySelector(".tile-actions")?.prepend(find, link);
      return cell;
    }
    return h("div", { class: "tilewrap" }, cell, h("div", { class: "tile-actions" }, find, link));
  }

  /** Сколько секунд ещё пауза после 429; 0 — можно спрашивать. */
  const waitLeft = (p: Panel) => (p.waitUntil === null ? 0 : Math.max(0, Math.ceil((p.waitUntil - Date.now()) / 1000)));

  /** Пауза после 429 с обратным отсчётом: раз в секунду перерисовать, по окончании — кнопки назад. */
  function startWait(id: number, seconds: number | null) {
    const p = panels.get(id);
    if (!p || !seconds) return;
    p.waitUntil = Date.now() + seconds * 1000;
    clearInterval(waitTimers.get(id));
    waitTimers.set(
      id,
      setInterval(() => {
        const cur = panels.get(id);
        if (!cur || waitLeft(cur) === 0) {
          clearInterval(waitTimers.get(id));
          waitTimers.delete(id);
          if (cur) cur.waitUntil = null;
        }
        refreshPanel(id);
      }, 1000),
    );
  }

  /** Список версий под строкой: «Последняя», версии от новой к старой, «Ещё» и «Найти подходящую». */
  function panelEl(r: RowDto): HTMLElement {
    const id = r.track_id;
    const p = panels.get(id)!;
    const chosenId = state.versions.get(id)?.id ?? null;
    const pick = (v: VersionDto | null) => {
      p.choice_revision++;
      if (v) state.versions.set(id, { id: v.id, display: v.display });
      else state.versions.delete(id);
      if (!selected.has(id) && selectable(r)) setSelected(id, true);
      renderTile(id);
      refreshPanel(id);
      syncSelection();
    };
    const option = (text: string, v: VersionDto | null) =>
      h("button", { class: "veropt", text, attrs: { type: "button", "aria-pressed": String((v?.id ?? null) === chosenId) }, on: { click: () => pick(v) } });
    const parts: HTMLElement[] = [h("p", { class: "note", text: `Какую версию «${r.name}» скачать` })];
    const list = h("div", { class: "veropts", attrs: { role: "group", "aria-label": `Версии ${r.name}` } }, option("Последняя (по умолчанию)", null), ...p.versions.map((v) => option(versionLabel(v), v)));
    parts.push(list);
    if (p.loading) parts.push(h("p", { class: "loading" }, "Спрашиваем Apple…", h("span", { class: "spin", attrs: { "aria-hidden": "true" } })));
    const wait = waitText(waitLeft(p));
    if (wait) parts.push(h("p", { class: "error", text: wait, attrs: { role: "status" } }));
    else if (p.error) parts.push(h("p", { class: "error", text: p.error, attrs: { role: "alert" } }));
    if (p.found) parts.push(h("p", { class: "note", text: p.found, attrs: { role: "status" } }));
    const actions = h("div", { class: "tile-actions" });
    const free = !p.loading && !wait;
    const again = recheckFrom(p.versions);
    if (again && free) actions.append(h("button", { class: "link", text: "Проверить остальные", attrs: { type: "button" }, on: { click: safe(() => loadVersions(r, again.before)) } }));
    if (!p.listed && free) actions.append(h("button", { class: "link", text: "Показать все версии", attrs: { type: "button" }, on: { click: safe(() => loadVersions(r, null)) } }));
    if (p.more && free && !again) actions.append(h("button", { class: "link", text: "Ещё старше", attrs: { type: "button" }, on: { click: safe(() => loadVersions(r, p.versions[p.versions.length - 1]?.id ?? null)) } }));
    const ios = phoneIos();
    if (ios && free) actions.append(h("button", { class: "link", text: `Найти подходящую для iOS ${ios}`, attrs: { type: "button" }, on: { click: safe(() => findVersion(r, ios)) } }));
    actions.append(
      h("button", {
        class: "link",
        text: "Закрыть",
        attrs: { type: "button" },
        on: {
          click: () => {
            panels.delete(id);
            clearInterval(waitTimers.get(id));
            waitTimers.delete(id);
            panelEls.get(id)?.remove();
            panelEls.delete(id);
            versionLinks.get(id)?.focus();
          },
        },
      }),
    );
    parts.push(actions);
    const el = h("div", { class: "verpanel" }, ...parts);
    panelEls.set(id, el);
    return el;
  }

  function refreshPanel(id: number) {
    const old = panelEls.get(id);
    const r = rows.find((x) => x.track_id === id);
    if (!old || !r || !panels.has(id)) return;
    const focused = old.contains(document.activeElement) ? (document.activeElement as HTMLElement).textContent : null;
    const el = panelEl(r);
    old.replaceWith(el);
    if (focused) [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === focused)?.focus();
  }

  /** Открыть список версий; `find` — сразу искать подходящую под iOS телефона. */
  async function openVersions(r: RowDto, find = false) {
    const ios = phoneIos();
    if (panels.has(r.track_id)) {
      // уже открыт (например, «Другая версия…» в карточке): показать его и перейти в него
      const el = panelEls.get(r.track_id);
      el?.scrollIntoView({ block: "nearest", behavior: "smooth" });
      (el?.querySelector<HTMLButtonElement>('.veropt[aria-pressed="true"]') ?? el?.querySelector<HTMLButtonElement>(".veropt"))?.focus({ preventScroll: true });
      if (find && ios) await findVersion(r, ios);
      return;
    }
    panels.set(r.track_id, { loading: true, versions: [], more: false, error: null, found: null, waitUntil: null, listed: false, choice_revision: 0 });
    renderList();
    panelEls.get(r.track_id)?.querySelector<HTMLButtonElement>(".veropt")?.focus();
    if (find && ios) await findVersion(r, ios);
    else await loadVersions(r, null);
  }

  /** Страница версий у Apple (не больше 10 запросов за раз; 429 — остановка и объяснение). */
  async function loadVersions(r: RowDto, before: string | null) {
    const p = panels.get(r.track_id);
    if (!p) return;
    p.loading = true;
    p.error = null;
    refreshPanel(r.track_id);
    try {
      const d = await call<VersionsDto>("app_versions", { trackId: r.track_id, before });
      p.listed = true;
      // переспрошенные заменяют свои «не проверено», новые — в конец
      const fresh = new Map(d.versions.map((v) => [v.id, v]));
      p.versions = [...p.versions.map((v) => fresh.get(v.id) ?? v), ...d.versions.filter((v) => !p.versions.some((x) => x.id === v.id))];
      if (before === null || p.versions[p.versions.length - 1]?.id === d.versions[d.versions.length - 1]?.id) p.more = d.more;
      p.error = d.error ? errorText(d.error) : null;
      startWait(r.track_id, d.wait_s);
    } catch (e) {
      p.error = errorText(asUiError(e));
    }
    p.loading = false;
    refreshPanel(r.track_id);
  }

  /** «Найти подходящую»: самая новая версия, вышедшая до следующей iOS; найденная сразу выбрана,
   * если человек за время запроса не выбрал другую и не сменил Apple ID. */
  async function findVersion(r: RowDto, ios: string) {
    const p = panels.get(r.track_id);
    if (!p || left || accountGeneration !== state.account_generation) return;
    const revision = p.choice_revision;
    const current = () => !left && panels.get(r.track_id) === p && accountGeneration === state.account_generation;
    p.loading = true;
    p.found = null;
    p.error = null;
    refreshPanel(r.track_id);
    try {
      const f = await call<FoundVersionDto>("find_version", { trackId: r.track_id });
      if (!current()) return;
      if (p.choice_revision === revision) {
        p.found = f.wait_s ? null : foundMessage(f, ios);
        if (f.wait_s) p.error = f.error ? errorText(f.error) : null;
        startWait(r.track_id, f.wait_s);
        if (f.version) {
          const v = f.version;
          if (!p.versions.some((x) => x.id === v.id)) p.versions = [...p.versions, v];
          state.versions.set(r.track_id, { id: v.id, display: v.display });
          if (!selected.has(r.track_id) && selectable(r)) setSelected(r.track_id, true);
          renderTile(r.track_id);
        }
      }
    } catch (e) {
      if (!current()) return;
      if (p.choice_revision === revision) p.error = errorText(asUiError(e));
    }
    if (!current()) return;
    p.loading = false;
    refreshPanel(r.track_id);
    syncSelection();
  }

  function renderFilters() {
    onlyRemovedBtn.hidden = chip === "removed";
    onlyRemovedBtn.setAttribute("aria-pressed", String(onlyRemoved));
    onlyUpdatesBtn.hidden = !withPhone || chip !== "phone";
    onlyUpdatesBtn.setAttribute("aria-pressed", String(onlyUpdates));
    onlyOffloadedBtn.hidden = !withPhone || chip !== "phone" || (!onlyOffloaded && !rows.some((r) => Boolean(r.offloaded)));
    onlyOffloadedBtn.setAttribute("aria-pressed", String(onlyOffloaded));
    compare.hidden = chip !== "history";
    historySortBtn.hidden = chip !== "history";
    historySortBtn.textContent = historySort === "date" ? "Сначала новые" : "По имени";
    brandBar.hidden = chip === "phone";
    for (const b of brandButtons) b.setAttribute("aria-pressed", String(selectedBrand === b.dataset.brand));
  }

  function resetAllFilters() {
    searchRevision++;
    search.value = query = "";
    searchLinkBtn.hidden = true;
    selectedBrand = null;
    onlyRemoved = false;
    onlyUpdates = false;
    onlyOffloaded = false;
    onlyMissing.checked = false;
    limits.clear();
    scheduleStore();
    renderChips();
    renderList();
  }

  function scheduleAutoCheck(sliced: { rows: RowDto[] }[]) {
    clearTimeout(autoCheckTimer);
    if (storeStatus === "loading") return;
    const activeFilter = query.trim() !== "" || selectedBrand !== null;
    const few = activeFilter ? idleRowsForAutoCheck(sliced, owned, 6) : [];
    if (!few.length || !state.account) return;
    autoCheckTimer = setTimeout(() => {
      if (left || accountGeneration !== state.account_generation) return;
      const next = new Map(owned);
      let changed = false;
      for (const id of few) {
        const cur = next.get(id);
        if (!cur || cur.kind === "idle") {
          next.set(id, { kind: "checking" });
          changed = true;
        }
      }
      if (!changed) return;
      owned = next;
      for (const id of few) renderTile(id);
      const ids = currentCheckingIds();
      if (ids.length) void call("check_owned", { trackIds: ids, recheck: false }).catch(() => undefined);
    }, 250);
  }

  function renderList() {
    tiles.clear();
    versionLinks.clear();
    findLinks.clear();
    panelEls.clear();
    groupLinks.length = 0;
    progressEls.length = 0;
    if (!loaded) {
      renderFilters();
      list.replaceChildren(h("p", { class: "loading" }, "Открываем…", h("span", { class: "spin", attrs: { "aria-hidden": "true" } })));
      renderBar();
      return;
    }
    const focusedId = (document.activeElement as HTMLElement | null)?.closest?.<HTMLElement>(".tile")?.dataset.id;
    savedShortcut.hidden = historyIds.size === 0;
    savedShortcut.textContent = "Открыть сохранённую · " + historyIds.size;
    onlyMissing.disabled = purchaseIds === null;
    if (purchaseIds === null) onlyMissing.checked = false;
    compareLabel.textContent = purchaseIds === null
      ? dto?.purchases_error
        ? "Покупки не загрузились — сравнение недоступно"
        : "Сравнение доступно после загрузки покупок"
      : "Нет в обычных покупках";
    renderFilters();
    const opts = filterOpts();
    const groups = visibleGroups(rows, chip, query, opts);
    const sliced = groups.map((g) => ({ ...g, rows: g.rows.slice(0, limits.get(g.key) ?? pageSize) }));
    const visibleCheckIds = visibleChecks(sliced, owned);
    if (visibleCheckIds.length) reportVisible(visibleCheckIds);
    found.textContent = "Найдено " + groups.reduce((total, g) => total + g.rows.length, 0);
    const plain = (chip === "all" || chip === "available") && query.trim() === "" && selectedBrand === null && !onlyRemoved;
    const parts: HTMLElement[] = banners();
    const table = h(
      "div",
      { class: withPhone ? "tbl" : "tbl without-device" },
      h("div", { class: "thead", attrs: { "aria-hidden": "true" } }, h("span"), h("span", { text: "Приложение" }), h("span", { text: "На этом Apple ID" }), h("span", { text: deviceCol() }), h("span", { text: "Размер" })),
    );
    parts.push(table);
    for (const g of groups) {
      const extra: HTMLElement[] = [];
      if (g.key === "catalog" && !g.rows.length && chip === "all" && plain) extra.push(h("p", { class: "empty", text: "В каталоге пока нет приложений." }));
      if (g.key === "buy" && plain) {
        if (purchasesLoading) extra.push(progressEl());
      }
      if (g.key === "store") {
        if (storeStatus === "loading") extra.push(h("p", { class: "loading" }, "Ищем в App Store…", h("span", { class: "spin", attrs: { "aria-hidden": "true" } })));
        else if (storeStatus === "error") extra.push(h("p", { class: "note", text: "App Store не ответил" }));
        else if (!g.rows.length && storeAnswered !== null && storeAnswered === storeTerm(query)) extra.push(h("p", { class: "empty", text: "В App Store ничего не нашлось" }));
        if (g.rows.length) extra.push(h("p", { class: "note group-hint", text: HIDDEN_PURCHASES_HINT }));
      }
      if (g.key === "phone" && !purchasesLoading) {
        const choices = sourceChoices(state.phones, sourceUdid);
        if (choices && (plain || g.rows.length)) extra.push(sourcePicker(choices));
        if (choices && plain && !g.rows.length) extra.push(h("p", { class: "empty", text: "На этом телефоне нет приложений, которых нет в каталоге и в российском App Store." }));
        if (g.rows.length) extra.push(h("p", { class: "note group-hint", text: SOURCE_HINT }));
      }
      if (g.key === "history" && g.rows.length) extra.push(h("p", { class: "note group-hint", text: HISTORY_HINT }));
      if (g.rows.length || extra.length) table.append(groupSection(g.key, g.title, g.rows, extra));
    }
    if (groups.every((g) => !g.rows.length)) {
      if (chip === "available" && plain && purchasesLoading) {
        parts.push(progressEl());
      } else {
        const msg = query.trim()
          ? emptySearchText(query)
          : chip === "history" && !historyIds.size
            ? "История пока пуста. Откройте страницу Apple, чтобы добавить ранее скачанные приложения."
            : chip === "available" && !onlyRemoved && selectedBrand === null && !purchasesLoading
              ? "Подтверждённых приложений пока нет. Проверьте «Удалённые из РФ» или загрузите «Историю Apple ID»."
              : "По выбранным фильтрам ничего не найдено.";
        parts.push(h("p", { class: "empty", text: msg }));
        const actions = h("div", { class: "empty-actions" });
        const rawId = searchId(query);
        if (rawId) {
          actions.append(h("button", { class: "btn go small", text: `Проверить ID ${rawId} в моём Apple ID`, attrs: { type: "button" }, on: { click: safe(addFromSearch) } }));
        }
        if (query.trim() || onlyRemoved || selectedBrand !== null || onlyUpdates || onlyMissing.checked) {
          actions.append(h("button", { class: "btn ghost small", text: "Сбросить фильтры", attrs: { type: "button" }, on: { click: resetAllFilters } }));
        }
        if (chip !== "history" && storeStatus !== "loading") {
          actions.append(
            h("button", {
              class: "btn ghost small",
              text: "Проверить историю Apple ID",
              attrs: { type: "button" },
              on: { click: () => (historyIds.size > 0 ? showHistoryGroup() : void fetchAccountHistory(false)) },
            }),
          );
        }
        actions.append(
          h("button", {
            class: "btn ghost small",
            text: "Импорт Apple Privacy (CSV/ZIP)",
            attrs: { type: "button" },
            on: { click: safe(importPrivacyFile) },
          }),
        );
        if (targetPhone()) {
          actions.append(h("button", { class: "btn ghost small", text: "Значки с iPhone", attrs: { type: "button" }, on: { click: safe(() => iconsDialog.open()) } }));
        }
        if (chip !== "removed" && !onlyRemoved) {
          actions.append(h("button", { class: "btn ghost small", text: "Удалённые из РФ", attrs: { type: "button" }, on: { click: () => selectChip("removed") } }));
        }
        if (actions.childElementCount) parts.push(actions);
        if (purchasesLoading) parts.push(progressEl());
      }
    }

    list.replaceChildren(...parts);
    if (focusedId) tiles.get(Number(focusedId))?.focus();
    if (curId === null || !tiles.has(curId)) {
      curId = tiles.keys().next().value ?? null;
      if (curId !== null) tiles.get(curId)?.classList.add("cur");
    }
    syncSelection();
    scheduleAutoCheck(sliced);
    void fetchIcons();
  }

  /** Rust проверяет видимые при поиске/фильтре строки первыми; прочие ждут. */
  function reportVisible(ids: number[]) {
    clearTimeout(visibleTimer);
    visibleTimer = setTimeout(() => {
      const key = ids.join(",");
      if (key === visibleSent) return;
      visibleSent = key;
      void call("owned_visible", { trackIds: ids }).catch(() => undefined);
    }, 300);
  }

  /** Одна строка после события `owned`: остальной список и фокус не трогаем. */
  function renderTile(id: number) {
    const old = tiles.get(id);
    const r = rows.find((x) => x.track_id === id);
    if (!old || !r) return;
    const had = document.activeElement === old;
    const t = tileEl(r);
    old.replaceWith(t);
    tiles.set(id, t);
    if (had) t.focus();
    if (id === curId) renderInspector();
  }

  function chosen(): RowDto[] {
    return rows.filter((r) => selected.has(r.track_id) && selectable(r));
  }

  function renderBar() {
    const items = chosen();
    const { count, size } = selectionSummary(items);
    const hidden = hiddenCount(items, chip, query, filterOpts());
    const label = selectionLabel(count, hidden);
    countEl.textContent = reviewing ? selectionLabel(count, 0) : label;
    iconsBtn.disabled = !targetPhone();
    iconsBtn.title = iconsBtn.disabled ? "Выберите подключённый iPhone на предыдущем шаге" : "Прочитать значки экрана Домой";
    reviewBtn.hidden = count === 0 && !reviewing;
    reviewBtn.textContent = reviewing ? "К поиску" : `Список (${count})`;
    startBtn.hidden = onlyBtn.hidden = false;
    if (reviewing) {
      const activeEl = document.activeElement as HTMLElement | null;
      const focusedId = review.contains(activeEl) ? activeEl?.closest<HTMLElement>(".review-item")?.dataset.id ?? null : null;
      const target = targetPhone()?.name;
      review.replaceChildren(h("p", { class: "review-target", text: target ? "Установить на " + target + " или сохранить копии на компьютере." : NO_PHONE_HINT }),
        ...items.map((r, idx) => {
          const picked = state.versions.get(r.track_id);
          const subtitle = picked
            ? (picked.display ?? "Выбранная версия")
            : (toIphone() && tooOldNote(r.min_ios, phoneIos()) ? "Только скачивание · требуется более новая iOS" : r.has_saved_copy ? "Есть локальная копия" : "Скачать из покупок Apple ID");
          return h("div", { class: "review-item", attrs: { "data-id": String(r.track_id) } }, appIcon(r), h("div", {}, h("strong", { text: r.name }),
            h("small", { text: subtitle })),
            h("button", { class: "link", text: "Убрать", attrs: { type: "button", "aria-label": "Убрать " + r.name }, on: { click: () => {
              const nextFocus = items[idx + 1]?.track_id ?? items[idx - 1]?.track_id ?? null;
              setSelected(r.track_id, false);
              syncSelection();
              if (nextFocus !== null) review.querySelector<HTMLButtonElement>(`.review-item[data-id="${nextFocus}"] button`)?.focus();
              else heading.focus();
            } } }));
        }));
      if (!count) review.append(h("p", { class: "empty", text: "Ничего не выбрано. Вернитесь к поиску, чтобы добавить приложение." }));
      if (focusedId) review.querySelector<HTMLButtonElement>(`.review-item[data-id="${focusedId}"] button`)?.focus();
    }
    sizeEl.textContent = count && size ? size : "";
    sizeEl.hidden = !sizeEl.textContent;
    clearBtn.hidden = count === 0;
    const bar = barState(count, !!targetPhone(), toIphone());
    startBtn.disabled = started || bar.go.disabled;
    startBtn.textContent = bar.go.text;
    onlyBtn.disabled = started || bar.only.disabled;
    onlyBtn.textContent = bar.only.text;
    barHint.textContent = bar.hint ?? "";
    barHint.hidden = !bar.hint;
  }

  function clearAll() {
    for (const r of chosen()) setSelected(r.track_id, false);
    syncSelection();
  }

  function onOwned(ev: OwnedEvent) {
    if (!rows.some((r) => r.track_id === ev.track_id)) return;
    owned = applyOwned(owned, ev);
    rows = applyOwnedRow(rows, ev);
    if (ev.error || ev.owned !== true) {
      autoSelect.delete(ev.track_id);
    } else if (autoSelect.delete(ev.track_id)) {
      const row = rows.find((r) => r.track_id === ev.track_id);
      if (row && selectable(row)) setSelected(ev.track_id, true);
    }
    if (!loaded) return;
    // ошибка «стоп» меняет все ждущие строки
    if (ev.error) renderList();
    else {
      renderTile(ev.track_id);
      renderChips();
      syncSelection();
    }
  }

  function onPurchasesProgress(p: PurchasesProgress) {
    progress = p;
    if (loaded && purchasesLoading) for (const el of progressEls) el.firstElementChild!.textContent = purchasesProgressText(p);
  }

  function onPurchases(d: RowsDto) {
    purchaseIds = d.purchase_ids ? new Set(d.purchase_ids) : null;
    dto = d;
    if (d.history_rows?.length) indexHistory(d.history_rows);
    // покупки построены для прежнего источника, а человек уже выбрал другой: группу перестроить
    const { rows: incoming, stale } = purchasesForSource(rows, d.rows, d.source_udid, chosenSource);
    if (!stale) {
      sourceUdid = d.source_udid;
      sourceError = null;
    }
    rows = withSaved(mergePurchases(rows, incoming));
    for (const r of rows) if (!owned.has(r.track_id)) owned.set(r.track_id, initialOwned([r]).get(r.track_id)!);
    purchasesLoading = false;
    if (loaded) {
      renderChips();
      renderList();
    }
    if (stale && chosenSource) {
      // сбой перечитывания показываем, а не глотаем: иначе строки «С этого iPhone» молча старые
      void loadSource(chosenSource).catch((e) => {
        sourceBusy = false;
        sourceError = errorText(asUiError(e));
        renderChips();
        renderList();
      });
    }
  }

  /** Строка из `add_by_link`: наверх, права есть, отмечена. */
  function takeLinkRow(row: RowDto) {
    rows = withSaved(addLinkRow(rows, row));
    owned = new Map(owned).set(row.track_id, { kind: "yes" });
    setSelected(row.track_id, true);
  }

  /** Несколько номеров (текст со ссылками, перетаскивание): каждый через `add_by_link` с проверкой
   * владения, по одному (`runBatch`). Итог — в `out`, рядом с ним «Отменить»; уход с «Выбора»
   * тоже останавливает. Пока идёт, новые номера ждут в `state.pendingLinks`. */
  async function addMany(ids: number[], out: HTMLElement) {
    if (linkBusy) {
      state.pendingLinks = mergePending(state.pendingLinks, ids);
      refreshSidebar();
      return;
    }
    linkBusy = true;
    batchStop = false;
    linkBtn.disabled = searchLinkBtn.disabled = true;
    out.hidden = true;
    out.after(cancelBtn);
    cancelBtn.hidden = false;
    let attempted = 0;
    const r = await runBatch(
      ids,
      async (id) => {
        attempted++;
        takeLinkRow(await call<RowDto>("add_by_link", { link: String(id) }));
        if (left) return;
        renderChips();
        renderList();
      },
      {
        cancelled: () => batchStop || left,
        step: (i, n) => (linkBtn.textContent = `Проверяем ${i} из ${n}…`),
        errorText: (e) => errorText(asUiError(e)),
      },
    );
    cancelBtn.hidden = true;
    out.textContent = batchText(r);
    out.hidden = false;
    linkBusy = false;
    linkBtn.disabled = searchLinkBtn.disabled = false;
    linkBtn.textContent = "Добавить";
    if (r.cancelled) {
      // Текущий id уже завершился (успехом или ошибкой); не тронутые возвращаются в общую очередь.
      const untouched = ids.slice(attempted);
      if (untouched.length) {
        state.pendingLinks = mergePending(untouched, state.pendingLinks);
        refreshSidebar();
      }
    } else takePending();
  }

  /** Номера, перетащенные до «Выбора» или пока шло добавление. */
  function takePending() {
    // Поздний ответ старого экрана не должен извлекать очередь нового/будущего «Выбора».
    if (left || linkBusy) return;
    const next = state.pendingLinks;
    if (!next.length) return;
    state.pendingLinks = [];
    state.dropNote = null;
    refreshSidebar();
    void addMany(next, dropMsg);
  }

  /** Перетащили в окно: номера — по ссылкам сюда же; копии уже в «Мои приложения». */
  function onDrop(d: DropDto) {
    const parts = dropMessages(d);
    if (d.copies.length) parts.unshift(`Сохранено в «Мои приложения»: ${d.copies.map((c) => c.name).join(", ")}`);
    dropMsg.textContent = parts.join(". ");
    dropMsg.hidden = !parts.length;
    if (d.ids.length) void addMany(d.ids, dropMsg);
  }

  async function addTextLinks(raw: string, out: HTMLElement, btn: HTMLButtonElement): Promise<boolean> {
    const link = raw.trim();
    if (!link || linkBusy) return false;
    const ids = await call<number[]>("links_in_text", { text: link }).catch(() => [] as number[]);
    if (left || accountGeneration !== state.account_generation) return false;
    if (ids.length > 1) {
      await addMany(ids, out);
      return true;
    }
    const prevLabel = btn.textContent ?? "";
    linkBusy = true;
    linkBtn.disabled = searchLinkBtn.disabled = true;
    btn.textContent = "Проверяем…";
    out.hidden = true;
    let ok = false;
    try {
      takeLinkRow(await call<RowDto>("add_by_link", { link }));
      if (!left && accountGeneration === state.account_generation) {
        renderChips();
        renderList();
      }
      ok = true;
    } catch (err) {
      if (!left && accountGeneration === state.account_generation) {
        out.textContent = errorText(asUiError(err));
        out.hidden = false;
      }
    }
    linkBusy = false;
    linkBtn.disabled = searchLinkBtn.disabled = false;
    btn.textContent = prevLabel;
    takePending();
    return ok;
  }

  async function addLink(e: Event) {
    e.preventDefault();
    if (await addTextLinks(linkInput.value, linkMsg, linkBtn)) linkInput.value = "";
  }

  async function addFromSearch() {
    if (await addTextLinks(search.value, dropMsg, searchLinkBtn)) {
      search.value = query = "";
      searchLinkBtn.hidden = true;
      storeAnswered = null;
      scheduleStore();
      renderChips();
      renderList();
    }
  }

  /** «Вернуть» или «Только скачать» (`downloadOnly`: в «Мои приложения», на телефон не ставить).
   * «Вернуть»: последняя версия, которой нужна iOS новее телефона, только скачивается. */
  async function start(downloadOnly: boolean) {
    if (started) return;
    const items = chosen();
    if (items.length === 0) return;
    if (!downloadOnly && !targetPhone()) return;
    startBtn.disabled = true;
    onlyBtn.disabled = true;
    started = true;
    state.choice = null;
    const ios = phoneIos();
    const tooOld = (r: RowDto) => !state.versions.has(r.track_id) && tooOldNote(r.min_ios, ios) !== null;
    const split = downloadOnly ? { install: [], downloadOnly: items } : splitStart(items, tooOld);
    const batches: [RowDto[], boolean][] = [
      [split.install, false],
      [split.downloadOnly, true],
    ];
    for (const [batch, only] of batches) {
      if (!batch.length) continue;
      for (const r of batch) {
        state.jobs.set(r.track_id, { track_id: r.track_id, name: r.name, row: r, state: { kind: "queued" }, fromSaved: null, downloadOnly: only } as Job);
      }
      const ids = batch.map((r) => r.track_id);
      try {
        const run = await call<RunDto>("start", { items: batch.map((r) => [r.track_id, r.name]), sameAppleId: state.sameAppleId ?? true, downloadOnly: only, versions: startVersions(ids, state.versions) });
        if (accountGeneration !== state.account_generation) return;
        state.run = run;
      } catch {
        // start в Rust не падает; на всякий случай строки остаются «В очереди»
        if (accountGeneration !== state.account_generation) return;
      }
    }
    // выбор версии — на один запуск: Rust помнит его для «Повторить»
    for (const r of items) state.versions.delete(r.track_id);
    go_if_current(mounted, "done");
  }

  async function loadPurchases() {
    purchaseIds = null;
    purchasesLoading = true;
    progress = null;
    if (dto) dto = { ...dto, purchases_error: null };
    if (loaded) renderList();
    await call("load_purchases");
  }

  async function load() {
    const isCurrent = () => !left && accountGeneration === state.account_generation;
    renderList();
    state.newIds = new Set(await call<number[]>("release_badges").catch(() => [] as number[]));
    if (!isCurrent()) return;
    const phone = targetPhone();
    if (state.withPhone && phone) {
      try {
        await call<InstalledDto[]>("installed_apps", { udid: phone.udid });
        if (!isCurrent()) return;
        withPhone = true;
      } catch (e) {
        if (!isCurrent()) return;
        installedError = asUiError(e);
        await call("clear_installed").catch(() => undefined);
      }
    } else {
      await call("clear_installed").catch(() => undefined);
    }
    if (!isCurrent()) return;
    try {
      const d = await call<RowsDto>("load_catalog_rows");
      if (!isCurrent()) return;
      // найденное в истории этим Apple ID раньше — снова на экране (и проверяется вместе со всем)
      indexHistory(d.history_rows ?? []);
      indexHistory(keptHistory(state.history, state.account?.email ?? null));
      rows = withSaved(d.rows);
    } catch (err) {
      if (!isCurrent()) return;
      indexHistory(keptHistory(state.history, state.account?.email ?? null));
      rows = withSaved([]);
      dropMsg.textContent = errorText(asUiError(err));
      dropMsg.hidden = false;
    }
    owned = initialOwned(rows);
    loaded = true;
    if (pendingHistoryOutcome) {
      const pending = pendingHistoryOutcome;
      pendingHistoryOutcome = null;
      applyHistoryOutcome(pending);
    }

    renderPhoneCard();
    renderChips();
    renderList();
    await loadPurchases();
    if (!isCurrent()) return;
    takePending();
  }

  const iconStatus = h("p", { class: "note", attrs: { role: "status" } });
  function setIconStatus(text: string, isError = false) {
    iconStatus.className = isError ? "error" : "note";
    iconStatus.setAttribute("role", isError ? "alert" : "status");
    iconStatus.textContent = text;
  }
  const iconsDialog = homeIconPicker(async (icon: HomeIcon, deviceId) => {
    const isCurrent = () => !left && accountGeneration === state.account_generation;
    if (!isCurrent()) return;
    closeFind();
    const revision = ++searchRevision;
    const applyFound = (term: string, runStoreSearch: boolean, matched?: RowDto) => {
      query = search.value = term;
      searchLinkBtn.hidden = !looksLikeLink(query);
      if (matched) {
        selectedBrand = null;
        onlyRemoved = false;
        onlyUpdates = false;
        onlyOffloaded = false;
        if (chip === "history" && !historyIds.has(matched.track_id)) chip = "available";
        if (chip === "phone" && matched.installed_version === null && !matched.offloaded) chip = "available";
      } else {
        chip = "all";
      }
      chips.hidden = false;
      if (runStoreSearch) scheduleStore();
      else {
        clearTimeout(storeTimer);
        storeReq++;
      }
      renderChips();
      renderList();
      list.scrollTop = 0;
    };
    const local =
      rows.find((r) => r.bundle_id.toLowerCase() === icon.bundle_id.toLowerCase() || (deviceId !== null && r.track_id === deviceId)) ??
      ([...icon.name.trim()].length >= 3
        ? rows.find((r) => matchesQuery(r.name, icon.name) || r.aliases.some((a) => matchesQuery(a, icon.name)))
        : undefined);
    applyFound(local?.name ?? icon.name, !local, local);
    setIconStatus("");
    if (local) return;
    setIconStatus("Ищем приложение в App Store…");
    try {
      const id = deviceId ?? await call<number | null>("lookup_icon", { bundleId: icon.bundle_id });
      if (!isCurrent() || revision !== searchRevision) return;
      if (!id) {
        setIconStatus(`Приложение «${icon.name}» не найдено в App Store — проверьте «Историю покупок» или добавьте по ссылке.`);
        return;
      }
      const known = rows.find((r) => r.track_id === id);
      if (known) {
        setIconStatus("");
        return applyFound(known.name, false, known);
      }
      const row = await call<RowDto>("add_by_link", { link: String(id) });
      if (!isCurrent() || revision !== searchRevision) return;
      rows = withSaved(addLinkRow(rows, row));
      owned.set(id, { kind: "yes" });
      setIconStatus("");
      applyFound(row.name, false, row);
    } catch (e) {
      if (isCurrent() && revision === searchRevision) setIconStatus(errorText(asUiError(e)), true);
    }
  }, () => withPhone);
  const heading = h("h2", { text: "Приложения" });
  const searchBox = h("label", { class: "searchbox" }, searchIcon(), search);
  const onlyRemovedBtn = h("button", {
    class: "filter-pill",
    text: "Только удалённые из App Store",
    attrs: { type: "button", "aria-pressed": "false" },
    on: {
      click: () => {
        onlyRemoved = !onlyRemoved;
        limits.clear();
        list.scrollTop = 0;
        renderList();
      },
    },
  });
  const onlyUpdatesBtn = h("button", {
    class: "filter-pill",
    text: "Есть новее",
    attrs: { type: "button", "aria-pressed": "false" },
    on: {
      click: () => {
        onlyUpdates = !onlyUpdates;
        if (onlyUpdates) onlyOffloaded = false;
        limits.clear();
        list.scrollTop = 0;
        renderList();
      },
    },
  });
  onlyUpdatesBtn.hidden = true;
  const onlyOffloadedBtn = h("button", {
    class: "filter-pill",
    text: "Сгруженные ☁️",
    attrs: { type: "button", "aria-pressed": "false" },
    on: {
      click: () => {
        onlyOffloaded = !onlyOffloaded;
        if (onlyOffloaded) onlyUpdates = false;
        limits.clear();
        list.scrollTop = 0;
        renderList();
      },
    },
  });
  onlyOffloadedBtn.hidden = true;
  const onlyMissing = h("input", { attrs: { type: "checkbox" }, on: { change: () => { limits.clear(); list.scrollTop = 0; renderList(); } } });
  const compareLabel = h("span");
  const compare = h("label", { class: "history-compare" }, onlyMissing, compareLabel);
  compare.hidden = true;
  const historySortBtn = h("button", {
    class: "filter-pill",
    text: "Сначала новые",
    attrs: { type: "button" },
    on: {
      click: () => {
        historySort = historySort === "date" ? "name" : "date";
        limits.clear();
        list.scrollTop = 0;
        renderList();
      },
    },
  });
  historySortBtn.hidden = true;
  const brandButtons = BRAND_FILTERS.map((b) => {
    const btn = h("button", {
      class: "brand-chip",
      text: b.label,
      attrs: { type: "button", "aria-pressed": "false", "data-brand": b.key },
      on: {
        click: () => {
          searchRevision++;
          selectedBrand = selectedBrand === b.key ? null : b.key;
          limits.clear();
          list.scrollTop = 0;
          renderList();
        },
      },
    });
    return btn;
  });
  const brandBar = h("div", { class: "brand-chips", attrs: { role: "group", "aria-label": "Быстрые фильтры по банкам и сервисам" } }, ...brandButtons);
  const searchTools = h(
    "div",
    { class: "search-tools" },
    h("div", { class: "search-entry" }, searchBox, searchLinkBtn, findLink),
    h("div", { class: "filter-bar" }, onlyRemovedBtn, onlyUpdatesBtn, onlyOffloadedBtn, compare, historySortBtn, found),
    brandBar,
  );
  const main = h("div", { class: "choose-main" }, list, inspector);
  const review = h("section", { class: "scroll review-list", attrs: { "aria-label": "Выбранные приложения" } });
  const reviewBtn = h("button", { class: "btn ghost", text: "Список (0)", attrs: { type: "button" }, on: { click: () => setReview(!reviewing) } });
  const back = h("button", { class: "link", text: "Назад", attrs: { type: "button" }, on: { click: () => reviewing ? setReview(false) : go("phone") } });
  function setReview(value: boolean) {
    findMore.hidden = true;
    reviewing = value;
    heading.textContent = value ? "К восстановлению" : "Приложения";
    searchTools.hidden = searchBox.hidden = main.hidden = chips.hidden = iconStatus.hidden = value;
    review.hidden = !value;
    footer.hidden = false;
    back.textContent = value ? "К поиску" : "Назад";
    renderBar();
    heading.focus();
  }
  const footer = h("div", { class: "selbar" },
      h("div", { class: "selinfo" }, countEl, h("div", { class: "selsub" }, sizeEl, clearBtn)),
      h("div", { class: "sp" }), back, reviewBtn, onlyBtn, startBtn);
  const el = h("div", { class: "body choose" },
    h("div", { class: "choose-top" },
      h("div", { class: "choose-head" }, heading),
      searchTools, iconStatus, resumeBanner(), dropMsg),
    main, findMore, review, iconsDialog.dialog,
    footer, barHint);
  heading.tabIndex = -1;
  review.hidden = true;
  void load().catch((e) => console.error(e));
  /** Подключили или отключили телефон: выбор источника над группой перерисовать. */
  function onPhones() {
    // «Вернуть» зависит от того, есть ли куда ставить: панель и карточка телефона — на каждое событие
    renderBar();
    renderPhoneCard();
    iconsDialog.onPhones();
    const key = state.phones.map((p) => p.udid).join(",");
    if (key === phonesKey) return;
    phonesKey = key;
    if (loaded && !purchasesLoading) renderList();
  }

  return {
    el,
    onOwned,
    onPhones,
    onPurchasesProgress,
    onPurchases,
    onDrop,
    onNewReleases: () => {
      if (loaded) renderList();
    },
    onHistoryProgress,
    onHistory,
    onAccount: () => {
      if (accountGeneration === state.account_generation) return;
      // Локальные rows/selected принадлежат прежнему Apple ID: полный remount, а не подмена подписи.
      go(state.account ? "choose" : "accounts");
    },
    // Уход с «Выбора» останавливает проверку прав: пустой список отменяет идущую.
    leave: () => {
      left = true;
      iconsDialog.close();
      clearTimeout(storeTimer);
      clearTimeout(autoCheckTimer);
      autoSelect.clear();
      storeReq++;
      clearTimeout(visibleTimer);
      for (const t of waitTimers.values()) clearInterval(t);
      if (!started && accountGeneration === state.account_generation) state.choice = { selected: [...selected] };
      void call("check_owned", { trackIds: [] }).catch(() => undefined);
    },
  };
});
