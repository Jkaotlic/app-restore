// Скрипт окна «История покупок Apple» (reportaproblem.apple.com). Вшивается в Rust строкой
// (`include_str!`) и ставится только этому окну. Безопасность: токены, cookie и заголовки сайта
// остаются в памяти страницы — наружу уходят только {adamId, name, type, date} приложений iPhone
// через одну команду `plugin:history|items`. Без внешних библиотек; разбор проверяет vitest.
// Сверху страницы — плашка «Войдите и пролистайте…» со счётчиком: только DOM и стили элемента,
// без внешних ресурсов; клики сквозь неё проходят.
(function (root) {
  "use strict";
  var PATH = "/api/purchase/search";
  var MAX_PAGES = 500;
  var DELAY_MS = 400;
  var RETRY_STATUSES = { 429: true, 502: true, 503: true, 504: true };
  var MAX_RETRIES = 2;
  /** Rust не читает пачку больше 500 записей и имя длиннее 1 КБ: режем здесь. */
  var MAX_SEND = 500;
  var MAX_NAME = 200;
  var MAX_ADAM_ID = 32;
  var BANNER_ID = "__app-restore-banner";

  function isSearchUrl(url) {
    try {
      var parsed = new URL(String(url), "https://reportaproblem.apple.com/");
      if (parsed.origin !== "https://reportaproblem.apple.com") return false;
      var path = parsed.pathname.replace(/\/+$/, "");
      return path.slice(-PATH.length) === PATH;
    } catch (e) {
      return false;
    }
  }

  /** Ответ `purchase/search` → приложения iPhone и следующая пачка; `null` — формат не тот. */
  function extractApps(json) {
    if (!json || typeof json !== "object" || !Array.isArray(json.purchases)) return null;
    var items = [];
    for (var i = 0; i < json.purchases.length; i++) {
      var p = json.purchases[i];
      if (!p || !Array.isArray(p.plis)) continue;
      for (var j = 0; j < p.plis.length; j++) {
        var pli = p.plis[j];
        if (!pli || pli.lineItemType !== "IOSApp" || pli.adamId === null || pli.adamId === undefined) continue;
        var lc = pli.localizedContent;
        items.push({
          adamId: String(pli.adamId),
          name: lc && typeof lc.nameForDisplay === "string" && lc.nameForDisplay.trim()
            ? lc.nameForDisplay
            : typeof pli.title === "string"
              ? pli.title
              : "",
          type: "IOSApp",
          date: typeof pli.pliDate === "string" ? pli.pliDate : null,
        });
      }
    }
    var next = typeof json.nextBatchId === "string" && json.nextBatchId ? json.nextBatchId : null;
    return { items: items, next: next };
  }

  /** Тело следующего запроса: сохраняет поля страницы и берёт `dsids` из ответа при необходимости. */
  function nextBody(pageBody, batchId, first) {
    var out = {};
    if (pageBody && typeof pageBody === "object" && !Array.isArray(pageBody)) {
      for (var k in pageBody) {
        if (Object.prototype.hasOwnProperty.call(pageBody, k)) out[k] = pageBody[k];
      }
    }
    var dsids = pageBody && Array.isArray(pageBody.dsids) && pageBody.dsids.length
      ? pageBody.dsids
      : first && first.query && Array.isArray(first.query.dsids)
        ? first.query.dsids
        : pageBody && Array.isArray(pageBody.dsids)
          ? pageBody.dsids
          : [];
    out.batchId = batchId;
    out.dsids = dsids;
    return out;
  }

  function decodeBody(body) {
    if (typeof body === "string") return Promise.resolve(body);
    if (!body) return Promise.resolve("");
    if (typeof ArrayBuffer !== "undefined" && (body instanceof ArrayBuffer || ArrayBuffer.isView(body))) {
      try {
        return Promise.resolve(new TextDecoder().decode(body));
      } catch (e) {
        return Promise.resolve("");
      }
    }
    if (typeof URLSearchParams !== "undefined" && body instanceof URLSearchParams) return Promise.resolve(body.toString());
    if (typeof body.text === "function") return body.text().catch(function () { return ""; });
    return Promise.resolve("");
  }

  function refreshHeaders(headers, respHeaders) {
    if (!respHeaders || typeof respHeaders.forEach !== "function") return;
    respHeaders.forEach(function (val, key) {
      var k = String(key).toLowerCase();
      if (k === "scnt" || k === "x-csrf-token" || k === "x-xsrf-token" || /^x-(?:csrf|apple-.*(?:token|session|nonce))/.test(k)) {
        try { headers.set(key, val); } catch (e) {}
      }
    });
  }

  function clipText(val, max) {
    var s = String(val).slice(0, max);
    if (s.length) {
      var last = s.charCodeAt(s.length - 1);
      if (last >= 0xd800 && last <= 0xdbff) s = s.slice(0, -1);
    }
    return s;
  }

  /** Первая пачка — ответ страницы; дальше по `nextBatchId`, не больше MAX_PAGES страниц. */
  async function crawl(first, pageBody, fetchPage, send, sleep) {
    var page = extractApps(first);
    if (!page) return void (await send([], true, "api_changed"));
    await send(page.items, !page.next, null);
    var pages = 1;
    var next = page.next;
    while (next) {
      if (pages >= MAX_PAGES) return void (await send([], true, null));
      await sleep(DELAY_MS);
      var json;
      try {
        json = await fetchPage(nextBody(pageBody, next, first));
      } catch (e) {
        return void (await send([], true, "http"));
      }
      page = extractApps(json);
      if (!page) return void (await send([], true, "api_changed"));
      pages++;
      next = page.next;
      await send(page.items, !next, null);
    }
  }

  /** Текст плашки. Просьба листать верна и тогда, когда скрипт догружает пачки сам. */
  function bannerText(found, phase) {
    if (phase === "done") return "Готово, найдено " + found + ". Если нужного нет — введите его название в поиск на этой странице, затем закройте окно.";
    if (phase === "error") return "Дальше история не загрузилась, найдено " + found + ". Возвращаемся в программу…";
    return "Войдите и пролистайте список покупок вниз до конца — так подгрузятся все приложения. Найдено: " + found;
  }

  /** Пачки не больше MAX_SEND, имя не длиннее MAX_NAME; поля — только {adamId, name, type, date}. */
  function packed(items) {
    var out = [];
    for (var i = 0; i < items.length; i += MAX_SEND) {
      out.push(
        items.slice(i, i + MAX_SEND).map(function (it) {
          return { adamId: String(it.adamId).slice(0, MAX_ADAM_ID), name: clipText(it.name, MAX_NAME), type: it.type, date: it.date };
        }),
      );
    }
    return out.length ? out : [[]];
  }

  /** Обёртка над отправкой: режет на пачки (`done` — только у последней) и считает разные приложения. */
  function reporter(send, show) {
    var seen = {};
    var found = 0;
    return async function (items, done, error, detail) {
      for (var i = 0; i < items.length; i++) {
        if (!seen[items[i].adamId]) {
          seen[items[i].adamId] = true;
          found++;
        }
      }
      var packs = packed(items);
      show(bannerText(found, error ? "error" : done ? "done" : "wait"));
      for (var j = 0; j < packs.length; j++) {
        var last = j === packs.length - 1;
        await send(packs[j], done && last, last ? error : null, last ? detail || null : null);
      }
    };
  }

  /** Плашка сверху страницы: одна, текст обновляется; страница могла её снести — ставим заново. */
  function showBanner(doc, text) {
    var el = doc.getElementById(BANNER_ID);
    if (!el) {
      el = doc.createElement("div");
      el.id = BANNER_ID;
      el.setAttribute("role", "status");
      var st = el.style;
      st.position = "fixed";
      st.top = "8px";
      st.left = "50%";
      st.transform = "translateX(-50%)";
      st.zIndex = "2147483647";
      st.maxWidth = "min(720px, calc(100% - 24px))";
      st.boxSizing = "border-box";
      st.padding = "8px 14px";
      st.borderRadius = "10px";
      st.background = "#13312f";
      st.color = "#ffffff";
      st.font = "500 13px/1.4 -apple-system, system-ui, sans-serif";
      st.textAlign = "center";
      st.boxShadow = "0 4px 14px rgba(19, 49, 47, 0.25)";
      st.pointerEvents = "none";
      (doc.body || doc.documentElement).append(el);
    }
    el.textContent = text;
  }

  function install(w) {
    if (w.__appRestoreHistoryHooked) return;
    w.__appRestoreHistoryHooked = true;
    var started = false;
    var manualMode = false;
    var origFetch = w.fetch.bind(w);
    var text = bannerText(0, "wait");
    var show = function (t) {
      text = t;
      try {
        if (w.document.body) showBanner(w.document, t);
      } catch (e) {
        // без плашки страница работает как обычно
      }
    };
    // до DOM плашку ставить некуда; SPA может пересобрать body — раз в 2 с ставим заново
    w.addEventListener("DOMContentLoaded", function () {
      show(text);
    });
    setInterval(function () {
      show(text);
    }, 2000);
    var send = reporter(function (items, done, error, detail) {
      return w.__TAURI_INTERNALS__.invoke("plugin:history|items", { items: items, done: done, error: error, detail: detail || null });
    }, show);
    var sleep = function (ms) {
      return new Promise(function (r) {
        setTimeout(r, ms);
      });
    };

    /** Первый ответ страницы (без batchId): дальше догружаем сами; при сбое — пассивный сбор при прокрутке. */
    function begin(url, method, headers, bodyText, json, respHeaders) {
      refreshHeaders(headers, respHeaders);
      if (manualMode) {
        var manualPage = extractApps(json);
        if (manualPage) {
          void send(manualPage.items, !manualPage.next, null, null).catch(function () {});
        }
        return;
      }
      if (started) return;
      if (!json || !Array.isArray(json.purchases)) {
        show("Ожидаем историю покупок. Завершите вход в Apple или обновите страницу.");
        return;
      }
      var pageBody = {};
      try {
        pageBody = JSON.parse(bodyText || "{}") || {};
      } catch (e) {
        pageBody = {};
      }
      if (pageBody.batchId) {
        var scrollPage = extractApps(json);
        if (scrollPage) void send(scrollPage.items, !scrollPage.next, null, null).catch(function () {});
        return;
      }
      started = true;
      var reqHeaders = new Headers(headers);
      if (!reqHeaders.has("content-type")) reqHeaders.set("content-type", "application/json");
      var reqMethod = String(method || "POST").toUpperCase();
      if (reqMethod === "GET" || reqMethod === "HEAD") reqMethod = "POST";
      var lastDetail = "network";
      var hasPage1 = false;
      var fetchPage = async function (body) {
        for (var attempt = 0; attempt <= MAX_RETRIES; attempt++) {
          var r;
          try {
            r = await origFetch(url, { method: reqMethod, headers: reqHeaders, body: JSON.stringify(body), credentials: "include" });
          } catch (e) {
            lastDetail = "network";
            if (attempt < MAX_RETRIES) {
              await sleep(DELAY_MS * (attempt + 1));
              continue;
            }
            throw e;
          }
          refreshHeaders(reqHeaders, r.headers);
          if (!r.ok) {
            lastDetail = "http_" + r.status;
            if (RETRY_STATUSES[r.status] && attempt < MAX_RETRIES) {
              await sleep(DELAY_MS * (attempt + 1));
              continue;
            }
            throw new Error("HTTP " + r.status);
          }
          try {
            return await r.json();
          } catch (e) {
            lastDetail = "bad_json";
            throw e;
          }
        }
      };
      var crawlSend = function (items, done, error) {
        if (!error) {
          hasPage1 = true;
          return send(items, done, null, null);
        }
        if (error === "http" && hasPage1) {
          manualMode = true;
          return send([], false, null, lastDetail);
        }
        return send(items, done, error, error === "http" ? lastDetail : null);
      };
      crawl(json, pageBody, fetchPage, crawlSend, sleep).catch(function () {
        if (hasPage1) {
          manualMode = true;
          return send([], false, null, lastDetail).catch(function () {});
        }
        return send([], true, "http", lastDetail).catch(function () {});
      }).finally(function () { started = false; });
    }

    w.fetch = function (input, init) {
      var observe;
      try {
        var url = typeof input === "string" ? input : input && input.url ? input.url : String(input);
        if (isSearchUrl(url)) {
          var isReq = typeof Request !== "undefined" && input instanceof Request;
          var headers = new Headers((init && init.headers) || (isReq ? input.headers : undefined));
          var method = (init && init.method) || (isReq ? input.method : "POST");
          var bodyP = init && init.body !== undefined ? decodeBody(init.body) : isReq ? input.clone().text() : Promise.resolve("");
          observe = function (p) {
            Promise.all([bodyP, p.then(function (r) { return r.ok ? r.clone().json().then(function (j) { return { j: j, h: r.headers }; }) : null; })])
              .then(function (v) { if (v[1]) begin(url, method, headers, v[0], v[1].j, v[1].h); })
              .catch(function () {});
          };
        }
      } catch (e) {
        // страница работает как обычно
      }
      var p = origFetch(input, init);
      if (observe) observe(p);
      return p;
    };

    var X = w.XMLHttpRequest && w.XMLHttpRequest.prototype;
    if (!X) return;
    var open = X.open;
    var setHeader = X.setRequestHeader;
    var xsend = X.send;
    X.open = function (method, url) {
      this.__arh = isSearchUrl(url) ? { method: method, url: String(url), headers: new Headers() } : null;
      return open.apply(this, arguments);
    };
    X.setRequestHeader = function (k, v) {
      if (this.__arh) {
        try {
          this.__arh.headers.append(k, v);
        } catch (e) {
          // запретный заголовок — браузер подставит сам
        }
      }
      return setHeader.apply(this, arguments);
    };
    X.send = function (body) {
      var meta = this.__arh;
      if (meta) {
        var xhr = this;
        var bodyP = decodeBody(body);
        xhr.addEventListener("load", function () {
          try {
            if (xhr.status < 200 || xhr.status >= 300) return;
            var json = xhr.responseType === "json" ? xhr.response : JSON.parse(xhr.responseText);
            var respHeaders = new Headers();
            if (typeof xhr.getAllResponseHeaders === "function") {
              var raw = xhr.getAllResponseHeaders() || "";
              raw.split(/\r?\n/).forEach(function (line) {
                var idx = line.indexOf(":");
                if (idx > 0) try { respHeaders.append(line.slice(0, idx).trim(), line.slice(idx + 1).trim()); } catch (e) {}
              });
            }
            bodyP.then(function (txt) { begin(meta.url, meta.method, meta.headers, txt, json, respHeaders); }).catch(function () {});
          } catch (e) {
            // не JSON — не наш ответ
          }
        });
      }
      return xsend.apply(this, arguments);
    };
  }

  root.__appRestoreHistory = { extractApps: extractApps, nextBody: nextBody, isSearchUrl: isSearchUrl, crawl: crawl, bannerText: bannerText, packed: packed, reporter: reporter, showBanner: showBanner };
  if (root.location && root.location.hostname === "reportaproblem.apple.com" && root.top === root && typeof root.fetch === "function") install(root);
})(globalThis);
