import { asUiError, call, safe, targetPhone } from "../app";
import { h } from "../dom";
import { errorText } from "../labels";
import { matchesQuery } from "../rows";
import type { InstalledDto } from "../types";

export interface HomeIcon {
  bundle_id: string;
  name: string;
}

export function homeIconPicker(
  find: (icon: HomeIcon, itemId: number | null) => Promise<void>,
  useInstalled: () => boolean = () => true,
) {
  const title = h("h3", { text: "Значки с экрана Домой", attrs: { id: "home-icons-title" } });
  const status = h("p", { class: "note", attrs: { role: "status" } });
  const retry = h("button", { class: "link", text: "Повторить", attrs: { type: "button" }, on: { click: safe(() => loadIcons()) } });
  retry.hidden = true;
  const list = h("div", { class: "home-icons-list" });
  const filter = h("input", { class: "input", attrs: { type: "search", placeholder: "Название или идентификатор", "aria-label": "Фильтр значков" } });
  const all = h("input", { attrs: { type: "checkbox" } });
  const dialog = h("dialog", { class: "home-icons", attrs: { "aria-labelledby": "home-icons-title" } },
    h("div", { class: "workflow-line" }, title, h("button", { class: "link", text: "Закрыть", attrs: { type: "button" }, on: { click: () => dialog.close() } })),
    h("div", { class: "workflow-line" }, status, retry), filter, h("label", { class: "icon-filter" }, all, " Включить найденные в списке установленных"), list);
  let icons: HomeIcon[] = [];
  let installed = new Map<string, InstalledDto>();
  let read = 0;
  let activeUdid: string | null = null;
  function render() {
    const q = filter.value.trim();
    const qLower = q.toLowerCase();
    const visible = icons.filter(
      (i) =>
        (all.checked || !installed.has(i.bundle_id)) &&
        (!q || matchesQuery(i.name, q) || matchesQuery(i.bundle_id, q) || (i.name + " " + i.bundle_id).toLowerCase().includes(qLower)),
    );
    list.replaceChildren(...visible.map((i) => h("button", {
      class: "icon-choice", attrs: { type: "button" }, on: { click: safe(async () => {
        dialog.close();
        await find(i, installed.get(i.bundle_id)?.item_id ?? null);
      }) },
    }, h("strong", { text: i.name }), h("small", { text: i.bundle_id }))));
    if (!visible.length) list.append(h("p", { class: "empty", text: "По этому фильтру значков нет." }));
  }
  filter.addEventListener("input", render);
  all.addEventListener("change", render);
  dialog.addEventListener("close", () => {
    read++;
    activeUdid = null;
  });
  function setStatus(text: string, isError: boolean) {
    status.className = isError ? "error" : "note";
    status.setAttribute("role", isError ? "alert" : "status");
    status.textContent = text;
  }
  async function loadIcons() {
    const phone = targetPhone();
    if (!phone) return;
    const seq = ++read;
    activeUdid = phone.udid;
    list.replaceChildren();
    filter.value = "";
    all.checked = false;
    filter.disabled = all.disabled = true;
    retry.hidden = true;
    setStatus("Читаем экран Домой и список приложений…", false);
    try {
      const [items, apps] = await Promise.all([
        call<HomeIcon[]>("home_screen_apps", { udid: phone.udid }),
        useInstalled() ? call<InstalledDto[]>("installed_apps", { udid: phone.udid }).catch(() => null) : Promise.resolve(null),
      ]);
      if (seq !== read || !dialog.open || targetPhone()?.udid !== phone.udid) return;
      icons = items;
      installed = new Map(apps?.map((a) => [a.bundle_id, a]));
      all.disabled = apps === null;
      filter.disabled = false;
      setStatus(
        apps === null
          ? useInstalled()
            ? "Список установленных недоступен. Показаны значки экрана Домой."
            : "Показаны значки экрана Домой. Выберите приложение для поиска."
          : "Показаны значки, которых нет в списке установленных. Выберите приложение для поиска.",
        false,
      );
      render();
    } catch (e) {
      if (seq !== read || !dialog.open) return;
      setStatus(errorText(asUiError(e)), true);
      retry.hidden = false;
    }
  }
  async function open() {
    if (dialog.open) return;
    const phone = targetPhone();
    if (!phone) return;
    dialog.showModal();
    await loadIcons();
  }
  function close() {
    read++;
    if (dialog.open) dialog.close();
  }
  function onPhones() {
    if (!dialog.open || activeUdid === null) return;
    if (targetPhone()?.udid !== activeUdid) {
      read++;
      icons = [];
      list.replaceChildren();
      filter.disabled = all.disabled = true;
      retry.hidden = !targetPhone();
      setStatus("Телефон отключился или сменился. Закройте окно или нажмите «Повторить».", true);
    }
  }
  return { dialog, open, close, onPhones };
}
