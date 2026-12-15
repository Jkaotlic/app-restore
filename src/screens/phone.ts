import { openUrl } from "@tauri-apps/plugin-opener";
import { asUiError, call, go, go_if_current, navigationToken, register, safe, setAccount, state, targetPhone, type Job, type NavigationToken } from "../app";
import { h, ipadIcon, phoneIcon } from "../dom";
import { staysOnRefusal } from "../copies";
import { accountBlock, canProceed, chooserNote, jobView, waitLeft, otherIdText, phoneView, sameFromMatch, showSkip, errorText } from "../labels";
import type { AccountMatchDto, PhoneAccountDto, PhoneDto, SwitchDto } from "../types";
import { appIcon } from "./choose";

/** «Apple Devices» в Microsoft Store. Та же ссылка разрешена в capabilities/default.json. */
export const APPLE_DEVICES_URL = "https://apps.microsoft.com/detail/9np83lwlpz9k";

const deviceIcon = (p: PhoneDto) => (phoneView(p).isIpad ? ipadIcon() : phoneIcon());

/** Строка задания на «Готово»: полоса под названием, состояние и «Повторить» справа. */
export function jobRow(job: Job, text: string, onRetry: (e: Event) => void, downloadOnly = false): HTMLElement {
  const v = jobView(job.state, job.fromSaved, downloadOnly, waitLeft(job.waitUntil, Date.now()));
  const failed = job.state.kind === "failed";
  const retry = v.retry ? h("button", { class: "btn ghost small", text: "Повторить", attrs: { type: "button" }, on: { click: onRetry } }) : null;
  let bar: HTMLElement | null = null;
  if (v.bar !== null) {
    bar =
      v.bar === "indeterminate"
        ? h("div", { class: "bar indeterminate" }, h("i"))
        : h("div", { class: "bar" }, h("i", { style: { width: `${v.bar}%` } }));
  }
  const ok = job.state.kind === "installed" || (downloadOnly && job.state.kind === "saved");
  const cls = failed ? "state bad" : ok ? "state ok" : "state";
  const right = h("span", { class: "right" }, h("span", { class: cls, text }), retry);
  return h("div", { class: "app" }, appIcon(job.row), h("span", { class: "t" }, h("b", { text: job.name }), bar), right);
}

export async function retryJob(id: number): Promise<void> {
  await call("retry", { trackId: id });
}

/** «Повторить» из строки задания: сразу «В очереди», а если сам вызов не прошёл — строка
 * возвращается к ошибке с её текстом, а не висит «В очереди» навсегда. */
export async function retryJobVisible(j: Job, render: () => void): Promise<void> {
  // A detached button from a replaced account mount must not revive its captured Job object.
  if (state.jobs.get(j.track_id) !== j) return;
  const prev = j.state;
  j.state = { kind: "queued" };
  render();
  try {
    await retryJob(j.track_id);
  } catch (e) {
    j.state = { kind: "failed", error: asUiError(e), saved: prev.kind === "saved" || j.fromSaved !== null };
    render();
  }
}

export async function refreshPhones(): Promise<void> {
  try {
    state.phones = await call<PhoneDto[]>("list_phones");
    state.phonesError = null;
  } catch (e) {
    state.phonesError = asUiError(e);
  }
  // первый ответ пришёл: дальше пустой список — правда «не подключён», а не «ещё ищем»
  state.phonesLoaded = true;
}

/** Свой выбор телефона экрана вместо общего (`choose_phone`): «Все копии». */
export interface PhonePick {
  phones(): PhoneDto[];
  choose(udid: string): void;
}

/** Что с телефоном: карточка, выбор из нескольких или «не подключён». Общая для «iPhone» и «Готово».
 * С `pick` выбор остаётся у экрана и не меняет, куда ставит главный поток. */
export function phoneStatus(onChange: () => void, pick?: PhonePick): { el: HTMLElement; render(): void } {
  const el = h("div", { attrs: { "aria-live": "polite" } });
  /** Сбой выбора устройства («Доверять»? кабель?) — показать, а не молча оставить карточку невыбранной. */
  let pickErr: string | null = null;

  function deviceCard(p: PhoneDto): HTMLElement {
    const v = phoneView(p);
    return h(
      "button",
      {
        class: p.target ? "device on" : "device",
        attrs: { type: "button", "aria-pressed": p.target ? "true" : "false" },
        on: {
          click: safe(async () => {
            pickErr = null;
            try {
              if (pick) pick.choose(p.udid);
              else await call("choose_phone", { udid: p.udid });
              await refreshPhones();
            } catch (e) {
              pickErr = errorText(asUiError(e));
            }
            render();
            onChange();
          }),
        },
      },
      deviceIcon(p),
      h("span", { class: "t" }, h("b", { text: v.title }), h("br"), h("span", { class: "note", text: v.subtitle })),
      p.target ? h("span", { class: "state", text: "Ставим сюда" }) : null,
    );
  }

  function render() {
    const phones = pick ? pick.phones() : state.phones;
    const err = state.phonesError;
    const parts: HTMLElement[] = [];
    const note = chooserNote(phones);
    if (phones.length === 1 && phones[0].target) {
      const v = phoneView(phones[0]);
      parts.push(
        h(
          "div",
          { class: "phone" },
          deviceIcon(phones[0]),
          h("div", { class: "t" }, h("b", { text: v.title }), h("br"), h("span", { class: "note", text: v.subtitle })),
        ),
      );
    } else if (phones.length > 0) {
      if (note) parts.push(h("p", { class: "note", text: note }));
      parts.push(h("div", { class: "devices" }, ...phones.map(deviceCard)));
    } else if (!pick && !state.phonesLoaded) {
      // первый запрос ещё не ответил: «не подключён» было бы поспешным выводом
      parts.push(
        h("div", { class: "phone" }, phoneIcon(), h("div", { class: "t" }, h("b", { text: "Ищем устройства…" }), h("br"), h("span", { class: "note", text: "Пара секунд" })), h("span", { class: "spin", attrs: { "aria-hidden": "true" } })),
      );
    } else {
      const text = err ? errorText(err) : "Подключите iPhone кабелем";
      const card = h(
        "div",
        { class: "phone" },
        phoneIcon(),
        h("div", { class: "t" }, h("b", { text: "iPhone не подключён" }), h("br"), h("span", { class: "note", text })),
      );
      if (err?.code === "drivers_missing") {
        card.append(
          h("button", {
            class: "btn ghost small",
            text: "Открыть Microsoft Store",
            attrs: { type: "button" },
            on: { click: () => void openUrl(APPLE_DEVICES_URL).catch(() => undefined) },
          }),
        );
      }
      parts.push(card);
    }
    if (phones.length > 0 && err) parts.push(h("p", { class: "error", text: errorText(err) }));
    if (pickErr) parts.push(h("p", { class: "error", attrs: { role: "alert" }, text: pickErr }));
    el.replaceChildren(...parts);
  }

  render();
  return { el, render };
}

/** Вопрос «тот же Apple ID?». Ответ пишется в `state.sameAppleId`. Общий для «iPhone» и «Готово». */
export function appleIdQuestion(onAnswer: () => void): { el: HTMLElement; render(): void } {
  const el = h("div", { class: "question" });
  function answer(same: boolean) {
    state.sameAppleId = same;
    render();
    onAnswer();
  }
  function render() {
    const yes = h("button", {
      class: "btn ghost small",
      text: "Да, тот же",
      attrs: { type: "button", "aria-pressed": state.sameAppleId === true ? "true" : "false" },
      on: { click: () => answer(true) },
    });
    const no = h("button", {
      class: "btn ghost small",
      text: "Нет, другой",
      attrs: { type: "button", "aria-pressed": state.sameAppleId === false ? "true" : "false" },
      on: { click: () => answer(false) },
    });
    const other = state.sameAppleId === false ? h("p", { text: otherIdText() }) : null;
    el.replaceChildren(h("b", { text: "На этом iPhone вход в тот же Apple ID?" }), h("div", { class: "opts" }, yes, no), ...(other ? [other] : []));
  }
  render();
  return { el, render };
}

/** Нормализованный Apple ID, с которым связан ответ `phone_account`. */
function checkedFor(): string {
  return state.account?.email.trim().toLowerCase() ?? "";
}

function currentMatch(udid: string, account: string): AccountMatchDto | null {
  const found = state.accountMatch;
  if (found?.udid !== udid || !("checked_for" in found.m) || found.m.checked_for !== account) return null;
  return found.m;
}

/** Проверить Apple ID телефона `udid` и запомнить итог только для неизменных UDID/аккаунта. */
export async function checkAccount(udid: string): Promise<PhoneAccountDto | null> {
  const account = checkedFor();
  let m: PhoneAccountDto = { kind: "unknown", checked_for: account };
  try {
    m = await call<PhoneAccountDto>("phone_account", { udid });
  } catch {
    // прочитать не вышло: спросим человека, если всё ещё тот же телефон и вход
  }
  if (targetPhone()?.udid !== udid || checkedFor() !== account || m.checked_for !== account) return null;
  state.accountMatch = { udid, m };
  state.sameAppleId = sameFromMatch(m);
  return m;
}

/** «Войти в Apple ID этого iPhone»: выход, ждущие задания убраны, вход с подставленным адресом. */
async function switchAccount(onRefused: (text: string) => void, mounted: NavigationToken): Promise<void> {
  let res: SwitchDto = { prefill: null, dropped: [] };
  try {
    res = await call<SwitchDto>("switch_account");
  } catch (e) {
    const ui = asUiError(e);
    // идёт скачивание — выходить нельзя, остаёмся
    if (staysOnRefusal(ui)) {
      onRefused(errorText(ui));
      return;
    }
    // выйти не вышло — всё равно даём войти заново
  }
  setAccount(null, res.dropped);
  state.loginPrefill = res.prefill;
  state.switchedAccount = true;
  state.withPhone = true;
  go_if_current(mounted, "login");
}

/** Блок про Apple ID на шаге iPhone: по итогу `phone_account` — ничего, предупреждение или вопрос. */
function accountBox(onChange: () => void, mounted: NavigationToken): { el: HTMLElement; render(): void; check(): void } {
  const el = h("div", { attrs: { "aria-live": "polite" } });
  const question = appleIdQuestion(onChange);
  let pending: { udid: string; account: string } | null = null;
  /** Отказ «Войти в Apple ID этого iPhone» (идёт скачивание). */
  let refusal: string | null = null;

  function render() {
    const t = targetPhone();
    const account = checkedFor();
    const known = t ? currentMatch(t.udid, account) : null;
    // Телефон выбран, итог этого аккаунта ещё не пришёл — без мелькания вопроса.
    if (t && !known && pending?.udid === t.udid && pending.account === account) {
      el.replaceChildren();
      return;
    }
    const b = accountBlock(known);
    if (b.kind === "none") {
      el.replaceChildren();
    } else if (b.kind === "question") {
      question.render();
      el.replaceChildren(question.el);
    } else {
      const mine = h("button", {
        class: "btn ghost small",
        text: "Перенести с моего Apple ID",
        attrs: { type: "button", "aria-pressed": state.sameAppleId === false ? "true" : "false" },
        on: {
          click: () => {
            state.sameAppleId = false;
            render();
            onChange();
          },
        },
      });
      const login = h("button", {
        class: "btn small",
        text: "Сменить аккаунт в AppRestore",
        attrs: { type: "button" },
        on: {
          click: safe(async () => {
            refusal = null;
            await switchAccount((text) => {
              refusal = text;
              render();
            }, mounted);
          }),
        },
      });
      const other = state.sameAppleId === false ? h("p", { text: otherIdText() }) : null;
      const why = refusal ? h("p", { class: "error", attrs: { role: "alert" }, text: refusal }) : null;
      el.replaceChildren(h("div", { class: "question" }, h("b", { text: b.text }), h("div", { class: "opts" }, login, mine), ...(other ? [other] : []), ...(why ? [why] : [])));
    }
  }

  /** Новый телефон или Apple ID — новая проверка. Тот же — прошлый итог и ответ остаются. */
  function check() {
    const t = targetPhone();
    const account = checkedFor();
    const known = t ? currentMatch(t.udid, account) : null;
    if (!t || !state.account || known || (pending?.udid === t.udid && pending.account === account)) {
      render();
      return;
    }
    const udid = t.udid;
    pending = { udid, account };
    state.sameAppleId = null;
    render();
    onChange();
    void checkAccount(udid).then((m) => {
      if (pending?.udid === udid && pending.account === account) pending = null;
      if (!m || targetPhone()?.udid !== udid || checkedFor() !== account) return;
      render();
      onChange();
    });
  }

  return { el, render, check };
}

register("phone", () => {
  const mounted = navigationToken();
  const nextBtn = h("button", {
    class: "btn",
    text: "Дальше",
    attrs: { type: "button" },
    on: {
      click: () => {
        if (!canProceed(state.phones, state.sameAppleId)) return;
        state.withPhone = true;
        go("choose");
      },
    },
  });
  const skipBtn = h("button", {
    class: "btn ghost",
    // без телефона «Вернуть» неактивна: на «Выборе» доступно только «Только скачать»
    text: "Без iPhone — только скачать",
    attrs: { type: "button" },
    on: {
      click: () => {
        state.withPhone = false;
        go("choose");
      },
    },
  });
  const back = h("button", { class: "link", text: "Назад", attrs: { type: "button" }, on: { click: () => go("accounts") } });

  const status = phoneStatus(() => renderNext());

  const account = accountBox(() => renderNext(), mounted);

  function renderNext() {
    nextBtn.disabled = !canProceed(state.phones, state.sameAppleId);
    // с выбранным устройством идут через «Дальше»
    skipBtn.hidden = !showSkip(state.phones);
  }

  function onPhones() {
    status.render();
    account.check();
    renderNext();
  }

  renderNext();
  void refreshPhones().then(onPhones);

  const el = h(
    "div",
    { class: "body phone" },
    h("h2", { text: "Подключите iPhone" }),
    h("p", { class: "lead", text: "Кабелем. На телефоне нажмите «Доверять»." }),
    status.el,
    account.el,
    h("div", { class: "push" }, nextBtn, skipBtn, back),
  );
  return { el, onPhones };
});
