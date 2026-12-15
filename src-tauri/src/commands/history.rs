//! «Найти всё, что вы скачивали»: окно `history` с reportaproblem.apple.com. Человек входит сам
//! (пароль программа не видит). Скрипт окна (`src/history-page.js`) читает ответы страницы
//! `purchase/search` и сам догружает пачки внутри страницы; сюда через `plugin:history|items`
//! приходят только номера и названия приложений. Токены, cookie и заголовки сайта страницу не
//! покидают: Rust их не читает, не пишет в журнал и в файлы. Хранилище окна — не сохраняемое
//! (`incognito`: nonPersistent на macOS), закрыли окно — сессии сайта нет.
//!
//! События (только главному окну): `history_progress` {found}, `history` {rows, found, error,
//! account, epoch}. `account`/`epoch` — нормализованный Apple ID и поколение при открытии окна.
//! Окно ходит только на https *.apple.com; окно авторизации использует ту же проверку переходов.
use super::AppState;
use super::logic::{RowDto, UiError, history_row};
use crate::history::{
    Collected, PageBatch, PageItem, Problem, ShortText, allowed_navigation, fresh, sanitize_detail,
    timed_out,
};
use serde::Serialize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, Webview, WebviewUrl, WebviewWindowBuilder};

pub const LABEL: &str = "history";
const AUTH_PREFIX: &str = "history-auth-";
static AUTH_SEQ: AtomicU64 = AtomicU64::new(1);
const URL: &str = "https://reportaproblem.apple.com/";
const SCRIPT: &str = include_str!("../../../src/history-page.js");
/// События истории — только сюда, не в окно Apple.
const MAIN: &str = "main";

pub(super) fn next_auth_label() -> String {
    format!("{AUTH_PREFIX}{}", AUTH_SEQ.fetch_add(1, Ordering::Relaxed))
}

pub(super) fn apply_batch(r: &mut Run, items: Vec<PageItem>, done: bool, error: Option<&str>) {
    r.ready = r.ready || (done && error.is_none());
    r.collected.add(items);
    r.last_batch = Some(Instant::now());
}

pub(super) struct Run {
    round: u64,
    /// Нормализованный Apple ID и эпоха, при которых окно открыли.
    email: Option<String>,
    epoch: u64,
    /// Поколение `HistoryStore`: явное «Забыть» отменяет сохранение этого захода.
    history_generation: u64,
    collected: Collected,
    opened: Instant,
    last_batch: Option<Instant>,
    ready: bool,
}

/// Идущий заход (`None` — окна нет или итог уже отдан).
#[derive(Default)]
pub struct HistoryRun {
    run: Mutex<Option<Run>>,
    round: Mutex<u64>,
}

#[derive(Clone, Serialize)]
struct Progress {
    found: usize,
    account: Option<String>,
}

#[derive(Clone, Serialize)]
pub(super) struct Outcome {
    pub(super) rows: Vec<RowDto>,
    /// Сколько разных приложений iPhone нашлось в истории (и уже известных тоже).
    pub(super) found: usize,
    pub(super) error: Option<String>,
    /// Исходный аккаунт нужен и тогда, когда событие доставлено уже после смены входа.
    pub(super) account: Option<String>,
    pub(super) epoch: u64,
}

/// Открыть окно истории (или показать уже открытое).
#[tauri::command]
pub async fn open_history(app: AppHandle) -> Result<(), UiError> {
    if let Some((_, w)) = app
        .webview_windows()
        .into_iter()
        .find(|(label, _)| label == LABEL || label.starts_with(AUTH_PREFIX))
    {
        let _ = w.set_focus();
        return Ok(());
    }
    let hr = app.state::<HistoryRun>();
    // Прежнее окно уже закрылось, но async finish() ещё не успел забрать Run — отдаём итог до нового захода.
    let stale_round = hr.run.lock().unwrap().as_ref().map(|r| r.round);
    if let Some(old_round) = stale_round {
        finish(&app, old_round, Some(Problem::Closed)).await;
    }
    let round = {
        let mut g = hr.round.lock().unwrap();
        *g += 1;
        *g
    };
    let st = app.state::<AppState>();
    let (email, epoch, history_generation) = loop {
        let identity = st.account_identity();
        let generation = identity
            .0
            .as_deref()
            .map(|e| st.history_store.generation(e))
            .unwrap_or(0);
        // «Забыть» текущего входа сначала меняет account/epoch, затем поколение истории.
        // Повторный снимок не даёт открывающемуся заходу захватить уже новое поколение.
        if st.account_identity() == identity {
            break (identity.0, identity.1, generation);
        }
    };
    *hr.run.lock().unwrap() = Some(Run {
        round,
        email,
        epoch,
        history_generation,
        collected: Collected::default(),
        opened: Instant::now(),
        last_batch: None,
        ready: false,
    });
    // хранилище окна не сохраняется (nonPersistent на macOS): закрыли — сессии сайта нет
    let built = URL.parse().map_err(|e| format!("{e}")).and_then(|url| {
        WebviewWindowBuilder::new(&app, LABEL, WebviewUrl::External(url))
            .title("История покупок Apple — войдите своим Apple ID")
            .inner_size(960.0, 720.0)
            .incognito(true)
            .initialization_script(SCRIPT)
            // ссылки Apple наружу и редиректы: окно — не браузер, чужие сайты не открываются
            .on_navigation(|url| {
                let ok = allowed_navigation(url);
                if !ok {
                    crate::log::write("history", "переход вне apple.com отклонён");
                }
                ok
            })
            // У входа свой window.opener: страница входа может закрыть своё окно после авторизации.
            .on_new_window({
                let app = app.clone();
                move |url, features| {
                    if !allowed_navigation(&url) {
                        return NewWindowResponse::Deny;
                    }
                    let child = WebviewWindowBuilder::new(
                        &app,
                        next_auth_label(),
                        WebviewUrl::External("about:blank".parse().unwrap()),
                    )
                    .window_features(features)
                    .title("Вход в Apple ID")
                    .incognito(true)
                    .on_navigation(|u| {
                        let ok = allowed_navigation(u);
                        if !ok {
                            crate::log::write(
                                "history",
                                "переход окна входа вне apple.com отклонён",
                            );
                        }
                        ok
                    })
                    .on_new_window(|_, _| NewWindowResponse::Deny)
                    .build();
                    match child {
                        Ok(window) => NewWindowResponse::Create { window },
                        Err(_) => NewWindowResponse::Deny,
                    }
                }
            })
            .build()
            .map_err(|e| format!("{e}"))
    });
    let window = match built {
        Ok(w) => w,
        Err(e) => {
            *hr.run.lock().unwrap() = None;
            crate::log::write("history", &format!("окно не открылось: {e}"));
            return Err(UiError {
                code: "history_window".into(),
                text: "Не удалось открыть окно истории покупок. Попробуйте ещё раз.".into(),
                retryable: true,
                ref_code: None,
            });
        }
    };
    crate::log::write("history", "окно открыто");
    let h = app.clone();
    window.on_window_event(move |e| {
        if matches!(e, tauri::WindowEvent::Destroyed) {
            let h = h.clone();
            tauri::async_runtime::spawn(
                async move { finish(&h, round, Some(Problem::Closed)).await },
            );
        }
    });
    // не вошли или пачки перестали идти — закрываем с понятной ошибкой
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let verdict = {
                let hr = h.state::<HistoryRun>();
                let run = hr.run.lock().unwrap();
                match run.as_ref() {
                    Some(r) if r.round == round && r.ready => return,
                    Some(r) if r.round == round => {
                        timed_out(r.opened.elapsed(), r.last_batch.map(|t| t.elapsed()))
                    }
                    _ => return,
                }
            };
            if let Some(p) = verdict {
                finish(&h, round, Some(p)).await;
                return;
            }
        }
    });
    Ok(())
}

/// Пачка от страницы окна `history` (remote-capability только для reportaproblem.apple.com).
/// `error` — код страницы (`api_changed`, `http`); любой другой — как `api_changed`.
#[tauri::command]
pub async fn items(
    app: AppHandle,
    webview: Webview,
    items: PageBatch,
    done: bool,
    error: Option<ShortText>,
    detail: Option<ShortText>,
) -> Result<(), ()> {
    if webview.label() != LABEL {
        return Err(());
    }
    if let Some(code) = detail.as_ref().and_then(|d| sanitize_detail(&d.0)) {
        crate::log::write(
            "history",
            &format!("автодогрузка остановлена ({code}), ручной сбор активен"),
        );
    }
    let err = error.as_ref().map(|e| e.0.as_str());
    let hr = app.state::<HistoryRun>();
    let (round, found, account, full, over) = {
        let mut run = hr.run.lock().unwrap();
        let Some(r) = run.as_mut() else { return Ok(()) };
        apply_batch(r, items.0, done, err);
        (
            r.round,
            r.collected.items.len(),
            r.email.clone(),
            r.collected.full(),
            r.collected.over_limit(),
        )
    };
    let _ = app.emit_to(MAIN, "history_progress", Progress { found, account });
    let problem = err.map(Problem::from_page);
    // пачек сверх MAX_BATCHES не читаем — и окно не держим открытым пустыми вызовами
    if full || over || problem.is_some() {
        finish(&app, round, problem).await;
    }
    Ok(())
}

/// Итог захода: окно закрывается, на «Выбор» уходят все найденные строки истории.
async fn finish(app: &AppHandle, round: u64, problem: Option<Problem>) {
    let run = {
        let hr = app.state::<HistoryRun>();
        let mut run = hr.run.lock().unwrap();
        if run.as_ref().map(|r| r.round) != Some(round) {
            return; // итог уже отдан (или это прежний заход)
        }
        run.take().unwrap()
    };
    for (label, w) in app.webview_windows() {
        if label.starts_with(AUTH_PREFIX) {
            let _ = w.close();
        }
    }
    let user_closed = problem == Some(Problem::Closed);
    let problem = if user_closed && run.ready {
        None
    } else {
        problem
    };
    if !user_closed && let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.close();
    }
    // итог — в главном окне: оно выходит вперёд, а не остаётся за другими программами
    if let Some(main) = app.get_webview_window(MAIN) {
        let _ = main.unminimize();
        let _ = main.set_focus();
    }
    let st = app.state::<AppState>();
    let outcome = outcome(&st, run, problem).await;
    let _ = app.emit_to(MAIN, "history", outcome);
}

/// Итог принадлежит исходному Apple ID даже при поздней доставке. Строки и `screen_extra`
/// отдаём только неизменной эпохе; исходные находки сохраняем за A независимо от текущего входа.
pub(super) async fn outcome(st: &AppState, run: Run, problem: Option<Problem>) -> Outcome {
    let found = run.collected.items.len();
    let account = run.email.clone();
    let epoch = run.epoch;
    let history_generation = run.history_generation;
    let current = || st.account_is_current(account.as_deref(), epoch);
    let not_forgotten = || {
        account
            .as_deref()
            .is_none_or(|a| st.history_store.generation(a) == history_generation)
    };
    let mut rows = vec![];
    let mut new_count = 0;
    if current() && not_forgotten() {
        let ids: Vec<i64> = run.collected.items.iter().map(|f| f.id).collect();
        let present_ru = if ids.is_empty() {
            None
        } else {
            st.lookup.present_in(&ids, "ru").await.ok().map(|p| p.ids)
        };
        if current() && not_forgotten() {
            let known = st.on_screen().await;
            if current() && not_forgotten() {
                let new = fresh(&run.collected.items, &known);
                let made = st
                    .with_ctx(|ctx| {
                        run.collected
                            .items
                            .iter()
                            .map(|f| history_row(f, ctx, present_ru.as_ref()))
                            .collect()
                    })
                    .await;
                // Проверка и запись под замками в порядке смены аккаунта: account → screen_extra.
                if not_forgotten()
                    && st.extend_screen_extra_if_current(
                        account.as_deref(),
                        epoch,
                        run.collected.items.iter().map(|f| f.id),
                    )
                {
                    new_count = new.len();
                    rows = made;
                }
            }
        }
    }
    // Найденное остаётся за исходным A после перехода к B или обычного выхода без «Забыть».
    // Явное «Забыть» меняет поколение и запрещает как запись, так и возврат строк для памяти UI.
    let remembered = account.as_deref().is_none_or(|at| {
        st.history_store
            .remember_if(at, &run.collected.items, history_generation)
    });
    if !remembered || !not_forgotten() {
        rows = vec![];
        new_count = 0;
    }
    // В журнал — только счётчики и вид ошибки, без названий, номеров и адресов.
    crate::log::write(
        "history",
        &format!("найдено {found}, новых {new_count}, итог {problem:?}"),
    );
    Outcome {
        rows,
        found,
        error: problem.map(|p| p.text(found)),
        account,
        epoch,
    }
}

#[cfg(test)]
pub(super) fn test_run(email: Option<&str>, epoch: u64, items: Vec<crate::history::Found>) -> Run {
    let email = email.map(crate::accounts::key).filter(|e| !e.is_empty());
    let mut collected = Collected::default();
    collected.items = items;
    collected.batches = 1;
    Run {
        round: 1,
        email,
        epoch,
        history_generation: 0,
        collected,
        opened: Instant::now(),
        last_batch: None,
        ready: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_latches_and_is_not_reset_by_later_incomplete_batches() {
        let mut r = test_run(Some("a@example.com"), 1, vec![]);
        apply_batch(&mut r, vec![], true, None);
        assert!(r.ready);
        apply_batch(&mut r, vec![], false, None);
        assert!(r.ready, "ready must stay true after a follow-up batch");
    }

    #[test]
    fn progress_includes_account_and_auth_labels_are_unique() {
        let p = Progress {
            found: 5,
            account: Some("a@example.com".into()),
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["found"], 5);
        assert_eq!(v["account"], "a@example.com");
        assert_ne!(next_auth_label(), next_auth_label());
        assert!(next_auth_label().starts_with(AUTH_PREFIX));
    }
}
