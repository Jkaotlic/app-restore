import { call, go, openLibraryButton, register, safe, state, targetPhone, type Job } from "../app";
import { h } from "../dom";
import { askAppleIdOnDone, doneText, isFinished, waitLeft } from "../labels";
import { etaMinutes, overallText, remainingBytes, speedMeter, togglePause } from "../queue";
import { appleIdQuestion, jobRow, phoneStatus, retryJobVisible } from "./phone";

register("done", () => {
  const accountGeneration = state.account_generation;
  const big = h("div", { class: "big-ok" });
  const list = h("div", { class: "scroll" });
  const status = phoneStatus(() => onPhones());
  const phoneBox = h("div");
  // Шаг iPhone пропустили, телефон появился: спросить про Apple ID до итоговых подписей.
  const question = appleIdQuestion(() => render());
  const questionBox = h("div");

  const again = h("button", {
    class: "btn ghost",
    text: "Вернуть ещё",
    attrs: { type: "button" },
    on: {
      click: () => {
        state.jobs = new Map();
        go("choose");
      },
    },
  });
  const back = h("button", { class: "link", text: "Назад", attrs: { type: "button" }, on: { click: () => go("choose") } });
  // «Пауза»: новые не начинаются, идущее скачивание обрывается и начнётся заново по «Продолжить»
  const pauseBtn = h("button", {
    class: "btn ghost small",
    attrs: { type: "button" },
    on: {
      click: safe(async () => {
        pauseBtn.disabled = true;
        try {
          // флаг — только после ответа Rust: не вышло — кнопка показывает правду
          state.paused = await togglePause(state.paused, (cmd) => call(cmd));
        } finally {
          pauseBtn.disabled = false;
          render();
        }
      }),
    },
  });
  const overall = h("div", { class: "overall", attrs: { role: "status" } }, big, pauseBtn);

  function render() {
    const jobs = [...state.jobs.values()];
    // «Только скачать»: сохранённое и есть итог
    const done = (j: Job) => j.state.kind === "installed" || (!!j.downloadOnly && j.state.kind === "saved");
    const n = jobs.filter(done).length;
    const finished = jobs.length > 0 && jobs.every((j) => isFinished(j.state, j.downloadOnly));
    // «3 из 12 · осталось ≈ 4 мин»: оценка — по средней скорости скачивания, неизвестна — не показываем
    const eta = etaMinutes(remainingBytes(jobs), speedMeter.bps);
    const [count, rest] = overallText(n, jobs.length, eta, state.paused && !finished).split(" · ");
    big.replaceChildren(count, ...(rest ? [h("span", { class: "eta", text: ` · ${rest}` })] : []));
    big.className = n === jobs.length && finished ? "big-ok" : "big-ok partial";
    again.hidden = !finished;
    pauseBtn.hidden = finished;
    pauseBtn.textContent = state.paused ? "Продолжить" : "Пауза";
    // Телефон показываем, пока есть что ставить и ставить некуда (или выбор не сделан).
    const waiting = jobs.some((j) => !isFinished(j.state, j.downloadOnly));
    phoneBox.replaceChildren(...(waiting && !targetPhone() ? [status.el] : []));
    const ask = askAppleIdOnDone(state.withPhone, state.sameAppleId, state.phones);
    // после ответа вопрос остаётся на виду: можно передумать; без телефона — убирается
    if (ask || (!state.withPhone && state.sameAppleId !== null && state.phones.length > 0)) questionBox.replaceChildren(question.el);
    else questionBox.replaceChildren();
    // без ответа подпись нейтральная: «Установлено»
    const same = state.sameAppleId;
    const now = Date.now();
    list.replaceChildren(
      ...jobs.map((j) => {
        const row = jobRow(
          j,
          doneText(j.state, j.fromSaved, same, j.downloadOnly, waitLeft(j.waitUntil, now)),
          safe(() => retryJobVisible(j, render)),
          j.downloadOnly,
        );
        if (j.downloadOnly && j.state.kind === "saved") row.querySelector(".right")?.append(openLibraryButton("btn ghost small", "Открыть папку"));
        return row;
      }),
    );
  }

  /** Телефон перерисовывается только по событию `phones`, а не на каждый шаг задания. */
  function onPhones() {
    status.render();
    render();
  }

  render();
  // пауза могла остаться с прошлого захода на «Готово»
  void call<boolean>("queue_paused")
    .then((p) => {
      state.paused = p;
      render();
    })
    .catch(() => undefined);
  const el = h(
    "div",
    { class: "body" },
    overall,
    // «Только скачать» и «Без iPhone» — на телефон ничего не ставится, заголовок честный
    h("h2", { text: state.withPhone || targetPhone() ? "Приложения на iPhone" : "Скачанные копии" }),
    phoneBox,
    questionBox,
    list,
    h(
      "div",
      { class: "saved" },
      "Копии лежат в папке «Мои приложения». Их можно поставить снова без App Store, даже когда Apple опять что-то сломает.",
    ),
    openLibraryButton("btn ghost small"),
    h("div", { class: "push" }, again, back),
  );
  // «повтор через N с» отсчитывается раз в секунду, пока кто-то ждёт Apple
  const tick = setInterval(() => {
    if ([...state.jobs.values()].some((j) => j.state.kind === "waiting")) render();
  }, 1000);
  return {
    el,
    onJob: render,
    onPhones,
    onAccount: () => {
      if (accountGeneration === state.account_generation) return;
      if (!state.account) go("accounts");
      else go(state.jobs.size ? "done" : "choose");
    },
    leave: () => clearInterval(tick),
  };
});
