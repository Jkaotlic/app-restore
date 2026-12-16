// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Account, AccountEntry, CopyDto, FoundVersionDto, PendingJobDto, PhoneAccountDto, PhoneDto, RowDto, RowsDto, RunDto, VersionDto } from "../types";
import type { Job, Screen } from "../app";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { currentScreen, go, setAccount, state } from "../app";
import "./accounts";
import "./allcopies";
import "./choose";
import "./done";
import "./login";
import "./phone";

const invokeMock = vi.mocked(invoke);
const listenMock = vi.mocked(listen);

const A: Account = { email: "a@example.com", name: "Account A" };
const B: Account = { email: "b@example.com", name: "Account B" };

function appRow(trackId: number, name: string): RowDto {
  return {
    track_id: trackId,
    bundle_id: `example.app${trackId}`,
    name,
    version: "1.0",
    removed_from_ru: false,
    has_saved_copy: false,
    owned: true,
    source: "purchase",
    letter: name.slice(0, 1),
    color: null,
    installed_version: null,
    available_version: null,
    install_state: "not_installed",
    ipad_only: false,
    unknown_account: false,
    aliases: [],
    category: null,
    size_bytes: 100,
    other_account: false,
    purchaser_masked: null,
    min_ios: null,
  };
}

const rowA = appRow(1, "App A");
const rowB = appRow(2, "App B");
const pendingA: PendingJobDto = { track_id: 1, name: "App A", download_only: false, size_bytes: null };
const phone: PhoneDto = {
  udid: "TEST-UDID",
  name: "Test iPhone",
  ios_version: "18.0",
  device_class: "iPhone",
  product_type: "iPhone17,1",
  target: true,
};

function deferred<T>(): { promise: Promise<T>; resolve(value: T): void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
}

async function flush(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
  await Promise.resolve();
  await Promise.resolve();
}

function backend(handler: (cmd: string, args?: Record<string, unknown>) => unknown): void {
  invokeMock.mockImplementation(((cmd: string, args?: Record<string, unknown>) => Promise.resolve(handler(cmd, args))) as typeof invoke);
}

function rowsForCurrentAccount(): RowsDto {
  return {
    rows: state.account?.email === B.email ? [rowB] : [rowA],
    ru_check_failed: false,
    purchases_error: null,
    source_udid: null,
  };
}

function accountList(): AccountEntry[] {
  return [A, B].map((account) => ({
    email: account.email,
    copies: 0,
    saved: true,
    current: state.account?.email === account.email,
  }));
}

function standardBackend(extra: (cmd: string, args?: Record<string, unknown>) => unknown = () => undefined): void {
  backend((cmd, args) => {
    const special = extra(cmd, args);
    if (special !== undefined) return special;
    switch (cmd) {
      case "list_accounts":
        return accountList();
      case "release_badges":
        return [];
      case "clear_installed":
      case "load_purchases":
      case "check_owned":
      case "owned_visible":
        return null;
      case "load_catalog_rows":
        return rowsForCurrentAccount();
      case "pending_jobs":
        return [];
      case "app_icons":
        return {};
      case "list_phones":
        return state.phones;
      case "queue_paused":
        return false;
      default:
        throw new Error(`Unexpected command: ${cmd}`);
    }
  });
}

async function mount(screen: Screen): Promise<void> {
  go(screen);
  await flush();
}

function button(text: string, root: ParentNode = document): HTMLButtonElement {
  const found = [...root.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === text);
  if (!found) throw new Error(`Button not found: ${text}`);
  return found;
}

function pickButton(email: string): HTMLButtonElement {
  const found = [...document.querySelectorAll<HTMLButtonElement>(".pick")].find((b) => b.textContent?.includes(email));
  if (!found) throw new Error(`Account not found: ${email}`);
  return found;
}

function visibleAppNames(): string[] {
  return [...document.querySelectorAll(".tile .nm, .body > .scroll .app b")].map((el) => el.textContent ?? "");
}

function generation(): number | undefined {
  return Reflect.get(state, "account_generation") as number | undefined;
}

beforeEach(() => {
  document.body.innerHTML = '<div id="app"></div>';
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
  Object.defineProperty(HTMLElement.prototype, "scrollTo", { configurable: true, value: vi.fn() });
  if (typeof HTMLDialogElement !== "undefined") {
    Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
      configurable: true,
      value(this: HTMLDialogElement) {
        if (this.open) throw new DOMException("Dialog is already open", "InvalidStateError");
        this.setAttribute("open", "");
      },
    });
    Object.defineProperty(HTMLDialogElement.prototype, "close", {
      configurable: true,
      value(this: HTMLDialogElement) {
        if (!this.open) return;
        this.removeAttribute("open");
        this.dispatchEvent(new Event("close"));
      },
    });
  }
  invokeMock.mockReset();
  listenMock.mockReset();
  listenMock.mockResolvedValue(() => undefined);
  standardBackend();
  state.screen = "warning";
  state.account = A;
  state.withPhone = false;
  state.choice = null;
  state.jobs = new Map();
  state.sameAppleId = null;
  state.run = null;
  state.accountMatch = null;
  state.loginPrefill = null;
  state.switchedAccount = false;
  state.addingAccount = false;
  state.loginNote = null;
  state.beforeCopies = "accounts";
  state.phones = [];
  state.phonesError = null;
  state.phonesLoaded = true;
  state.update = null;
  state.keychainNote = null;
  state.newIds = new Set();
  state.pendingLinks = [];
  state.dropNote = null;
  state.pickCopy = null;
  state.versions = new Map();
  state.paused = false;
  state.history = null;
});

afterEach(async () => {
  // Leave through the real navigator so timers and listeners owned by a mounted screen are cleaned up.
  if (state.screen !== "accounts") go("accounts");
  else currentScreen()?.leave?.();
  await flush();
});

describe("mounted account generation", () => {
  it("replaces choose A rows and selection when deferred switch to B completes after returning to choose", async () => {
    await mount("choose");
    const initialTile = document.querySelector<HTMLButtonElement>(".tile");
    expect(initialTile?.textContent).toContain("App A");
    initialTile?.click();

    await mount("accounts");
    const switching = deferred<{ restored: boolean; account: Account; prefill: string | null; dropped: number[]; error: null; can_skip_save: boolean }>();
    standardBackend((cmd) => (cmd === "use_account" ? switching.promise : undefined));
    pickButton(B.email).click();
    await flush();
    await mount("choose");
    expect(document.querySelector(".tile")?.textContent).toContain("App A");
    expect(document.querySelectorAll('.tile[aria-pressed="true"]')).toHaveLength(1);
    const before = generation() ?? 0;

    switching.resolve({ restored: true, account: B, prefill: null, dropped: [], error: null, can_skip_save: false });
    await flush();
    await flush();

    expect(state.account).toEqual(B);
    expect(state.screen).toBe("choose");
    expect(visibleAppNames()).toEqual(["App B"]);
    expect(document.querySelectorAll('.tile[aria-pressed="true"]')).toHaveLength(0);
    expect(generation()).toBe(before + 1);
  });

  it("invalidates choose A when deferred forget signs out after returning to choose", async () => {
    await mount("choose");
    document.querySelector<HTMLButtonElement>(".tile")?.click();
    await mount("accounts");
    const forgetting = deferred<{ dropped: number[]; signed_out: boolean; error: null }>();
    standardBackend((cmd) => (cmd === "forget_account" ? forgetting.promise : undefined));
    const row = pickButton(A.email).closest(".app");
    expect(row).not.toBeNull();
    button("Забыть", row!).click();
    await flush();
    await mount("choose");
    const before = generation() ?? 0;

    forgetting.resolve({ dropped: [], signed_out: true, error: null });
    await flush();
    await flush();

    expect(state.account).toBeNull();
    expect(visibleAppNames()).not.toContain("App A");
    expect(document.querySelectorAll('.tile[aria-pressed="true"]')).toHaveLength(0);
    expect(state.screen).toBe("accounts");
    expect(generation()).toBe(before + 1);
  });

  it("invalidates done jobs when a deferred account switch completes after returning to done", async () => {
    const job: Job = { track_id: rowA.track_id, name: rowA.name, row: rowA, state: { kind: "queued" }, fromSaved: null };
    state.jobs = new Map([[job.track_id, job]]);
    await mount("done");
    expect(visibleAppNames()).toContain("App A");
    await mount("accounts");
    const switching = deferred<{ restored: boolean; account: Account; prefill: string | null; dropped: number[]; error: null; can_skip_save: boolean }>();
    standardBackend((cmd) => (cmd === "use_account" ? switching.promise : undefined));
    pickButton(B.email).click();
    await flush();
    await mount("done");
    const before = generation() ?? 0;

    switching.resolve({ restored: true, account: B, prefill: null, dropped: [job.track_id], error: null, can_skip_save: false });
    await flush();
    await flush();

    expect(state.account).toEqual(B);
    expect(state.jobs.size).toBe(0);
    expect(visibleAppNames()).not.toContain("App A");
    expect(generation()).toBe(before + 1);
  });

  it("removes failed A jobs and their stale retry path on B while preserving copy installs", async () => {
    const failedA: Job = {
      track_id: rowA.track_id,
      name: rowA.name,
      row: rowA,
      state: { kind: "failed", error: { code: "timeout", text: "Таймаут", retryable: true }, saved: false },
      fromSaved: null,
    };
    const copy: Job = {
      track_id: -9,
      name: "Copy",
      row: { ...appRow(9, "Copy"), track_id: -9 },
      state: { kind: "failed", error: { code: "device", text: "Нет устройства", retryable: true }, saved: true },
      fromSaved: null,
    };
    state.jobs = new Map([[failedA.track_id, failedA], [copy.track_id, copy]]);
    await mount("done");
    await mount("accounts");
    const switching = deferred<{ restored: boolean; account: Account; prefill: string | null; dropped: number[]; error: null; can_skip_save: boolean }>();
    standardBackend((cmd) => (cmd === "use_account" ? switching.promise : undefined));
    pickButton(B.email).click();
    await flush();
    await mount("done");
    const staleRow = [...document.querySelectorAll(".body > .scroll .app")].find((row) => row.textContent?.includes("App A"));
    const staleRetry = staleRow?.querySelector<HTMLButtonElement>("button");
    expect(staleRetry?.textContent).toBe("Повторить");

    switching.resolve({ restored: true, account: B, prefill: null, dropped: [], error: null, can_skip_save: false });
    await flush();
    await flush();

    expect(state.account).toEqual(B);
    expect(state.jobs.has(failedA.track_id)).toBe(false);
    expect(state.jobs.get(copy.track_id)).toBe(copy);
    expect(visibleAppNames()).toEqual(["Copy"]);
    expect([...document.querySelectorAll("button")].filter((b) => b.textContent === "Повторить")).toHaveLength(1);
    const retriesBefore = invokeMock.mock.calls.filter(([cmd]) => cmd === "retry").length;
    staleRetry?.click();
    await flush();
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "retry")).toHaveLength(retriesBefore);
    expect(failedA.state.kind).toBe("failed");
  });

  it("drops a late start result from choose A after account B invalidates that mount", async () => {
    const starting = deferred<{ same_apple_id: boolean; email: string }>();
    const switching = deferred<{ restored: boolean; account: Account; prefill: string | null; dropped: number[]; error: null; can_skip_save: boolean }>();
    standardBackend((cmd) => {
      if (cmd === "start") return starting.promise;
      if (cmd === "use_account") return switching.promise;
      return undefined;
    });
    await mount("choose");
    document.querySelector<HTMLButtonElement>(".tile")?.click();
    button("Только скачать 1").click();
    await flush();
    expect(state.jobs.size).toBe(1);

    await mount("accounts");
    pickButton(B.email).click();
    await flush();
    await mount("choose");
    switching.resolve({ restored: true, account: B, prefill: null, dropped: [rowA.track_id], error: null, can_skip_save: false });
    await flush();
    await flush();
    expect(visibleAppNames()).toEqual(["App B"]);

    starting.resolve({ same_apple_id: true, email: A.email });
    await flush();
    await flush();

    expect(state.account).toEqual(B);
    expect(state.jobs.size).toBe(0);
    expect(state.run).toBeNull();
    expect(state.screen).toBe("choose");
    expect(visibleAppNames()).toEqual(["App B"]);
  });
});

describe("guarded navigation after deferred operations", () => {
  it("applies deferred login state but stays on accounts after the user leaves during listen", async () => {
    state.account = null;
    const listener = deferred<() => void>();
    listenMock.mockImplementationOnce((() => listener.promise) as typeof listen);
    const loggingIn = deferred<{ email: string; name: string; dropped: number[] }>();
    standardBackend((cmd) => (cmd === "login" ? loggingIn.promise : undefined));
    await mount("login");
    const email = document.querySelector<HTMLInputElement>('input[type="email"]')!;
    const password = document.querySelector<HTMLInputElement>('input[type="password"]')!;
    email.value = B.email;
    password.value = "not-a-real-password";
    document.querySelector<HTMLFormElement>("form.login")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();

    button("Назад").click();
    await flush();
    expect(state.screen).toBe("accounts");
    listener.resolve(() => undefined);
    await flush();
    loggingIn.resolve({ ...B, dropped: [] });
    await flush();
    await flush();

    expect(state.account).toEqual(B);
    expect(state.screen).toBe("accounts");
    expect(document.querySelector("h2")?.textContent).toBe("Выберите Apple ID");
  });

  it("applies deferred phone sign-out state but stays on accounts after the user leaves", async () => {
    state.phones = [phone];
    const match: PhoneAccountDto = { kind: "different", phone_masked: "ph***@example.com", checked_for: A.email };
    state.accountMatch = { udid: phone.udid, m: match };
    const switching = deferred<{ prefill: string; dropped: number[] }>();
    standardBackend((cmd) => (cmd === "switch_account" ? switching.promise : undefined));
    await mount("phone");
    button("Сменить аккаунт в AppRestore").click();
    await flush();

    button("Назад").click();
    await flush();
    expect(state.screen).toBe("accounts");
    switching.resolve({ prefill: "phone@example.com", dropped: [] });
    await flush();
    await flush();

    expect(state.account).toBeNull();
    expect(state.loginPrefill).toBe("phone@example.com");
    expect(state.screen).toBe("accounts");
    expect(document.querySelector("h2")?.textContent).toBe("Выберите Apple ID");
  });

  it("registers deferred resumed jobs but stays on phone after the user leaves choose", async () => {
    const resuming = deferred<{ jobs: PendingJobDto[]; run: { same_apple_id: boolean; email: string } }>();
    standardBackend((cmd) => {
      if (cmd === "pending_jobs") return [pendingA];
      if (cmd === "resume_pending") return resuming.promise;
      return undefined;
    });
    await mount("choose");
    button("Продолжить").click();
    await flush();

    button("Назад").click();
    await flush();
    expect(state.screen).toBe("phone");
    resuming.resolve({ jobs: [pendingA], run: { same_apple_id: true, email: A.email } });
    await flush();
    await flush();

    expect(state.jobs.get(pendingA.track_id)?.name).toBe("App A");
    expect(state.run?.email).toBe(A.email);
    expect(state.screen).toBe("phone");
    expect(document.querySelector("h2")?.textContent).toBe("Подключите iPhone");
  });

  it("does not restore deferred resume A jobs or run after account B replaces A", async () => {
    const resuming = deferred<{ jobs: PendingJobDto[]; run: { same_apple_id: boolean; email: string } }>();
    const switching = deferred<{ restored: boolean; account: Account; prefill: string | null; dropped: number[]; error: null; can_skip_save: boolean }>();
    standardBackend((cmd) => {
      if (cmd === "pending_jobs") return [pendingA];
      if (cmd === "resume_pending") return resuming.promise;
      if (cmd === "use_account") return switching.promise;
      return undefined;
    });
    await mount("choose");
    button("Продолжить").click();
    await flush();

    button("Войти в другой Apple ID").click();
    await flush();
    pickButton(B.email).click();
    await flush();
    switching.resolve({ restored: true, account: B, prefill: null, dropped: [], error: null, can_skip_save: false });
    await flush();
    await flush();
    expect(state.account).toEqual(B);
    expect(state.jobs.size).toBe(0);
    expect(state.run).toBeNull();

    resuming.resolve({ jobs: [pendingA], run: { same_apple_id: true, email: A.email } });
    await flush();
    await flush();

    expect(state.account).toEqual(B);
    expect(state.jobs.size).toBe(0);
    expect(state.run).toBeNull();
    expect(state.screen).toBe("phone");
  });

  it("does not restore deferred resume A jobs or run after A signs out", async () => {
    const resuming = deferred<{ jobs: PendingJobDto[]; run: { same_apple_id: boolean; email: string } }>();
    const forgetting = deferred<{ dropped: number[]; signed_out: boolean; error: null }>();
    standardBackend((cmd) => {
      if (cmd === "pending_jobs") return [pendingA];
      if (cmd === "resume_pending") return resuming.promise;
      if (cmd === "forget_account") return forgetting.promise;
      return undefined;
    });
    await mount("choose");
    button("Продолжить").click();
    await flush();

    button("Войти в другой Apple ID").click();
    await flush();
    const accountRow = pickButton(A.email).closest(".app");
    expect(accountRow).not.toBeNull();
    button("Забыть", accountRow!).click();
    await flush();
    forgetting.resolve({ dropped: [], signed_out: true, error: null });
    await flush();
    await flush();
    expect(state.account).toBeNull();
    expect(state.jobs.size).toBe(0);
    expect(state.run).toBeNull();

    resuming.resolve({ jobs: [pendingA], run: { same_apple_id: true, email: A.email } });
    await flush();
    await flush();

    expect(state.account).toBeNull();
    expect(state.jobs.size).toBe(0);
    expect(state.run).toBeNull();
    expect(state.screen).toBe("accounts");
  });
});

describe("pending start and copy install deduplication", () => {
  it("keeps both start actions disabled through phones/owned events until both batches finish", async () => {
    const incompatible = { ...appRow(2, "Old App"), min_ios: "99.0" };
    const starts: { args: Record<string, unknown> | undefined; response: ReturnType<typeof deferred<RunDto>> }[] = [];
    standardBackend((cmd, args) => {
      if (cmd === "installed_apps") return [];
      if (cmd === "load_catalog_rows") return { ...rowsForCurrentAccount(), rows: [rowA, incompatible] };
      if (cmd === "start") {
        const response = deferred<RunDto>();
        starts.push({ args, response });
        return response.promise;
      }
      return undefined;
    });
    state.phones = [phone];
    state.withPhone = true;
    await mount("choose");
    document.querySelector<HTMLButtonElement>('.tile[data-id="1"]')?.click();
    document.querySelector<HTMLButtonElement>('.tile[data-id="2"]')?.click();

    button("Вернуть 2 на iPhone").click();
    expect(starts).toHaveLength(1);
    expect(starts[0].args).toMatchObject({ downloadOnly: false, items: [[1, "App A"]] });
    const nudge = () => {
      currentScreen()?.onPhones?.();
      currentScreen()?.onOwned?.({ track_id: 1, owned: true, error: null, available_version: null, install_state: "not_installed" });
    };
    const clickBoth = () => {
      button("Вернуть 2 на iPhone").click();
      nudge();
      button("Только скачать 2").click();
    };

    nudge();
    expect(button("Вернуть 2 на iPhone").disabled).toBe(true);
    expect(button("Только скачать 2").disabled).toBe(true);
    clickBoth();
    expect(starts).toHaveLength(1);

    starts[0].response.resolve({ same_apple_id: true, email: A.email });
    await flush();
    expect(starts).toHaveLength(2);
    expect(starts[1].args).toMatchObject({ downloadOnly: true, items: [[2, "Old App"]] });
    nudge();
    expect(button("Вернуть 2 на iPhone").disabled).toBe(true);
    expect(button("Только скачать 2").disabled).toBe(true);
    clickBoth();
    expect(starts).toHaveLength(2);

    starts[1].response.resolve({ same_apple_id: true, email: A.email });
    await flush();
    expect(starts.map((s) => s.args?.downloadOnly)).toEqual([false, true]);
  });

  it("cannot install the same copy again after the command returns or while its job is active", async () => {
    const copy: CopyDto = {
      path: "/library/example.ipa",
      track_id: 123,
      bundle_id: "com.example.copy",
      name: "Copied App",
      version: "1.0",
      ipad_only: false,
      purchaser_masked: null,
    };
    let installCalls = 0;
    standardBackend((cmd) => {
      if (cmd === "all_copies") return [copy];
      if (cmd === "copy_account_match") return { kind: "unknown" };
      if (cmd === "install_copy") {
        installCalls++;
        return -7;
      }
      return undefined;
    });
    state.phones = [phone];
    state.pickCopy = copy.path;
    await mount("copies");
    const install = button("Поставить на Test iPhone");
    expect(install.disabled).toBe(false);

    install.click();
    expect(install.disabled).toBe(true);
    await flush();
    install.click();
    await flush();

    expect(installCalls).toBe(1);
    expect(install.disabled).toBe(true);

    await mount("accounts");
    await mount("copies");
    document.querySelector<HTMLInputElement>('input[name="copy"]')!.click();
    await flush();
    const remountedInstall = button("Поставить на Test iPhone");
    expect(remountedInstall.disabled).toBe(true);
    state.jobs.get(-7)!.state = { kind: "installing", percent: 25 };
    currentScreen()?.onJob?.();
    expect(remountedInstall.disabled).toBe(true);
    state.jobs.get(-7)!.state = { kind: "installed" };
    currentScreen()?.onJob?.();
    expect(remountedInstall.disabled).toBe(false);
  });

  it("keeps a remounted copy pending before install_copy resolves and issues only one call", async () => {
    const copy: CopyDto = {
      path: "/library/deferred.ipa",
      track_id: 456,
      bundle_id: "com.example.deferred",
      name: "Deferred Copy",
      version: "2.0",
      ipad_only: false,
      purchaser_masked: null,
    };
    const installing = deferred<number>();
    let installCalls = 0;
    standardBackend((cmd) => {
      if (cmd === "all_copies") return [copy];
      if (cmd === "copy_account_match") return { kind: "unknown" };
      if (cmd === "install_copy") {
        installCalls++;
        return installing.promise;
      }
      return undefined;
    });
    state.phones = [phone];
    state.pickCopy = copy.path;
    await mount("copies");
    button("Поставить на Test iPhone").click();
    expect(installCalls).toBe(1);

    await mount("accounts");
    await mount("copies");
    document.querySelector<HTMLInputElement>('input[name="copy"]')!.click();
    await flush();
    const remountedInstall = button("Поставить на Test iPhone");
    remountedInstall.click();
    expect(installCalls).toBe(1);
    expect(remountedInstall.disabled).toBe(true);

    installing.resolve(-9);
    await flush();
    expect(installCalls).toBe(1);
    expect(remountedInstall.disabled).toBe(true);
    expect(state.jobs.get(-9)?.state).toEqual({ kind: "queued" });
  });
});

describe("remaining UI consistency", () => {
  it("UI-07 keeps ForgetDto.error visible after the account list reloads", async () => {
    standardBackend((cmd) =>
      cmd === "forget_account"
        ? { dropped: [], signed_out: false, error: { code: "keychain_delete_failed", text: "Не удалось удалить сохранённый вход", retryable: true } }
        : undefined,
    );
    await mount("accounts");
    const accountRow = pickButton(A.email).closest(".app");
    expect(accountRow).not.toBeNull();

    button("Забыть", accountRow!).click();
    await flush();

    const alert = document.querySelector<HTMLElement>('.body > p[role="alert"]');
    expect(alert?.hidden).toBe(false);
    expect(alert?.textContent).toContain("Не удалось удалить сохранённый вход");
    expect(pickButton(A.email)).toBeDefined();
  });

  it("UI-08 selects only current selectable rows after owned replaces a group row", async () => {
    standardBackend((cmd) => (cmd === "load_catalog_rows" ? { ...rowsForCurrentAccount(), rows: [rowA, rowB] } : undefined));
    await mount("choose");
    currentScreen()?.onOwned?.({ track_id: rowA.track_id, owned: true, error: null, available_version: null, install_state: "installed" });
    const group = document.querySelector<HTMLElement>('section[data-group="buy"]');
    expect(group).not.toBeNull();

    button("Выбрать все в группе", group!).click();

    expect(document.querySelector('.tile[data-id="1"]')?.getAttribute("aria-pressed")).toBe("false");
    expect(document.querySelector('.tile[data-id="2"]')?.getAttribute("aria-pressed")).toBe("true");
  });

  it("UI-09 resets active chip and query and opens the history collection", async () => {
    await mount("choose");
    document.querySelector<HTMLButtonElement>('[data-chip="removed"]')!.click();
    const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
    search.value = "zz";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    const historyRow: RowDto = { ...appRow(3, "History App"), source: "history" };
    currentScreen()?.onHistory?.({ rows: [historyRow], found: 1, error: null, account: A.email, epoch: 1 });
    expect(document.querySelector(".trows")?.textContent ?? "").not.toContain("History App");
    const banner = document.querySelector<HTMLElement>(".body .banner");
    expect(banner).not.toBeNull();

    button("Показать", banner!).click();

    expect(search.value).toBe("");
    expect(document.querySelector('[data-chip="history"]')?.getAttribute("aria-pressed")).toBe("true");
    const historyTile = [...document.querySelectorAll<HTMLElement>(".tile")].find((el) => el.textContent?.includes("History App"));
    expect(historyTile).toBeDefined();
    expect(document.activeElement).toBe(search);
  });

  it("UI-10 cancels a scheduled App Store search on leave", async () => {
    await mount("choose");
    vi.useFakeTimers();
    try {
      const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
      search.value = "store";
      search.dispatchEvent(new Event("input", { bubbles: true }));

      go("accounts");
      await vi.advanceTimersByTimeAsync(500);

      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "search_store")).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("UI-10 does not restart owned checks when an in-flight search completes after leave", async () => {
    const searching = deferred<RowDto[]>();
    standardBackend((cmd) => (cmd === "search_store" ? searching.promise : undefined));
    await mount("choose");
    vi.useFakeTimers();
    try {
      const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
      search.value = "store";
      search.dispatchEvent(new Event("input", { bubbles: true }));
      await vi.advanceTimersByTimeAsync(400);
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "search_store")).toHaveLength(1);

      go("accounts");
      const afterLeave = invokeMock.mock.calls.length;
      searching.resolve([{ ...appRow(9, "Store App"), source: "store" }]);
      await vi.advanceTimersByTimeAsync(0);

      const lateChecks = invokeMock.mock.calls.slice(afterLeave).filter(([cmd]) => cmd === "check_owned");
      expect(lateChecks).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps untouched and newer multi-ID drops deduplicated when cancel resolves in flight", async () => {
    const adding = deferred<RowDto>();
    standardBackend((cmd) => (cmd === "add_by_link" ? adding.promise : undefined));
    await mount("choose");
    currentScreen()?.onDrop?.({ copies: [], ids: [10, 11, 12], errors: [], no_files: false });
    await flush();
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "add_by_link")).toHaveLength(1);

    button("Отменить").click();
    currentScreen()?.onDrop?.({ copies: [], ids: [13, 11, 13], errors: [], no_files: false });
    expect(state.pendingLinks).toEqual([13, 11]);
    adding.resolve({ ...appRow(10, "Attempted"), source: "link" });
    await flush();
    await flush();

    expect(state.pendingLinks).toEqual([11, 12, 13]);
    expect(state.pendingLinks).not.toContain(10);
    expect(new Set(state.pendingLinks).size).toBe(state.pendingLinks.length);
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "add_by_link").map(([, args]) => (args as Record<string, unknown> | undefined)?.link)).toEqual(["10"]);
  });

  it("UI-11 keeps dragged links pending when a stale single-link add completes", async () => {
    const adding = deferred<RowDto>();
    standardBackend((cmd) => {
      if (cmd === "links_in_text") return [10];
      if (cmd === "add_by_link") return adding.promise;
      return undefined;
    });
    await mount("choose");
    const input = document.querySelector<HTMLInputElement>('input[aria-label="Ссылка App Store"]')!;
    input.value = "https://apps.apple.com/app/example/id10";
    document.querySelector<HTMLFormElement>('form[aria-label="Добавить по ссылке App Store"]')!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "add_by_link")).toHaveLength(1);
    currentScreen()?.onDrop?.({ copies: [], ids: [20, 21], errors: [], no_files: false });
    expect(state.pendingLinks).toEqual([20, 21]);

    button("Назад").click();
    await flush();
    expect(state.screen).toBe("phone");
    adding.resolve({ ...appRow(10, "Linked App"), source: "link" });
    await flush();
    await flush();

    expect(state.pendingLinks).toEqual([20, 21]);
  });
});

const manualVersion: VersionDto = { id: "100", display: "1.0", released: null, checked: true };
const foundVersion: VersionDto = { id: "200", display: "2.0", released: null, checked: true };

function versionBackend(finding: ReturnType<typeof deferred<FoundVersionDto>>): void {
  const incompatible = { ...rowA, min_ios: "99.0" };
  standardBackend((cmd) => {
    if (cmd === "installed_apps") return [];
    if (cmd === "load_catalog_rows") return { ...rowsForCurrentAccount(), rows: [incompatible] };
    if (cmd === "app_versions") return { versions: [manualVersion, foundVersion], more: false, error: null, wait_s: null };
    if (cmd === "find_version") return finding.promise;
    return undefined;
  });
}

async function startDeferredFind(finding: ReturnType<typeof deferred<FoundVersionDto>>): Promise<void> {
  versionBackend(finding);
  state.phones = [phone];
  state.withPhone = true;
  await mount("choose");
  document.querySelector<HTMLButtonElement>('.tile[data-id="1"]')?.click();
  button("Другая версия…").click();
  await flush();
  button(`Найти подходящую для iOS ${phone.ios_version}`).click();
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "find_version")).toBe(true);
}

function foundDto(): FoundVersionDto {
  return { version: foundVersion, next_ios: 19, none_older: false, exhausted: false, error: null, wait_s: null };
}

describe("version choice revision", () => {
  it("keeps a manual other-version pick made after find_version started", async () => {
    const finding = deferred<FoundVersionDto>();
    await startDeferredFind(finding);
    button("1.0", document.querySelector(".verpanel")!).click();
    expect(state.versions.get(rowA.track_id)).toEqual({ id: manualVersion.id, display: manualVersion.display });

    finding.resolve(foundDto());
    await flush();

    expect(state.versions.get(rowA.track_id)).toEqual({ id: manualVersion.id, display: manualVersion.display });
  });

  it("keeps a manual latest-version pick made after find_version started", async () => {
    const finding = deferred<FoundVersionDto>();
    await startDeferredFind(finding);
    button("Последняя (по умолчанию)", document.querySelector(".verpanel")!).click();
    expect(state.versions.has(rowA.track_id)).toBe(false);

    finding.resolve(foundDto());
    await flush();

    expect(state.versions.has(rowA.track_id)).toBe(false);
  });

  it("drops find_version from an invalidated account generation", async () => {
    const finding = deferred<FoundVersionDto>();
    await startDeferredFind(finding);
    setAccount(B);
    await flush();
    expect(state.account).toEqual(B);

    finding.resolve(foundDto());
    await flush();

    expect(state.versions.has(rowA.track_id)).toBe(false);
    expect(state.account).toEqual(B);
  });

  it("ignores history_progress emitted for a different account", async () => {
    await mount("choose");
    setAccount(B);
    await flush();
    const bannerBefore = document.querySelector(".hx-msg")?.textContent ?? "";
    currentScreen()?.onHistoryProgress?.({ found: 14, account: A.email });
    await flush();
    expect(document.querySelector(".hx-msg")?.textContent ?? "").toBe(bannerBefore);

    currentScreen()?.onHistoryProgress?.({ found: 14, account: B.email });
    await flush();
    expect(document.querySelector(".hx-msg")?.textContent ?? "").toContain("14");
  });
});

describe("v0.3.8 choose and homeicons fixes", () => {
  it("NEW-02/03/04: homeIconPicker guards double-open, closes on leave, avoids installed_apps without phone mode, and reports missing removed app", async () => {
    state.phones = [phone];
    state.withPhone = false;
    const homeIcons = deferred<{ bundle_id: string; name: string }[]>();
    const calls: string[] = [];
    standardBackend((cmd) => {
      calls.push(cmd);
      if (cmd === "home_screen_apps") return homeIcons.promise;
      if (cmd === "lookup_icon") return null;
      return undefined;
    });
    await mount("choose");
    button("Где ещё искать?").click();
    const openIcons = button("Значки с iPhone");
    expect(() => {
      openIcons.click();
      openIcons.click();
    }).not.toThrow();
    expect(calls).not.toContain("installed_apps");
    const dialog = document.querySelector<HTMLDialogElement>("dialog.home-icons")!;
    expect(dialog.open).toBe(true);

    homeIcons.resolve([{ bundle_id: "ru.removed.app", name: "Removed App" }]);
    await flush();
    dialog.querySelector<HTMLButtonElement>(".icon-choice")!.click();
    await flush();
    const status = document.querySelector(".choose-top > p[role='status'], .choose-top > p[role='alert']");
    expect(status?.textContent ?? "").toContain("не найдено в App Store");

    // Typing in search clears the icon status
    const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
    search.value = "other";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    expect(status?.textContent ?? "").toBe("");

    // Leaving choose closes an open icons dialog
    openIcons.click();
    expect(dialog.open).toBe(true);
    go("accounts");
    await flush();
    expect(dialog.open).toBe(false);
  });

  it("NEW-05: review preserves focus on remove/events and treats chosen display=null version as selected", async () => {
    state.phones = [phone];
    state.withPhone = true;
    const oldRow: RowDto = { ...rowA, min_ios: "99.0" };
    const extraRow: RowDto = appRow(3, "Extra App");
    standardBackend((cmd) => {
      if (cmd === "installed_apps") return [];
      if (cmd === "load_catalog_rows") return { rows: [oldRow, extraRow], ru_check_failed: false, purchases_error: null, source_udid: null };
      return undefined;
    });
    await mount("choose");
    // Open version panel and wait; pick a manual version with display = null
    state.versions.set(oldRow.track_id, { id: "999", display: null });
    document.querySelector<HTMLButtonElement>(`.tile[data-id="${oldRow.track_id}"]`)!.click();
    document.querySelector<HTMLButtonElement>(`.tile[data-id="${extraRow.track_id}"]`)!.click();
    button("Список (2)").click();

    const reviewText = document.querySelector(".review-list")?.textContent ?? "";
    expect(reviewText).not.toContain("Только скачивание · требуется более новая iOS");

    // Background owned update must keep focus inside review if a button was focused
    const removeBtn = document.querySelector<HTMLButtonElement>(`.review-item button[aria-label="Убрать ${oldRow.name}"]`)!;
    removeBtn.focus();
    currentScreen()?.onOwned?.({ track_id: extraRow.track_id, owned: true, error: null, available_version: "2.0", install_state: "update_available" });
    expect(document.activeElement?.getAttribute("aria-label")).toBe(`Убрать ${oldRow.name}`);

    // Clicking "Убрать" focuses the next remaining remove button instead of dropping to body
    document.querySelector<HTMLButtonElement>(`.review-item button[aria-label="Убрать ${oldRow.name}"]`)!.click();
    expect(document.activeElement?.getAttribute("aria-label")).toBe(`Убрать ${extraRow.name}`);
  });

  it("NEW-06/07/08/09: truncated group shows count, early onHistory is not all-fresh, onlyMissing resets when disabled, load guards leave", async () => {
    const many = Array.from({ length: 65 }, (_, i) => appRow(100 + i, `App ${i}`));
    const loadCatalog = deferred<RowsDto>();
    standardBackend((cmd) => (cmd === "load_catalog_rows" ? loadCatalog.promise : undefined));
    await mount("choose");

    // NEW-07: onHistory arrives while load_catalog_rows is still loading (same pre-existing row in catalog)
    currentScreen()?.onHistory?.({ rows: [{ ...appRow(100, "App 100"), source: "history" }], found: 1, error: null, account: A.email, epoch: 1 });
    loadCatalog.resolve({ rows: many, history_rows: [{ ...appRow(100, "App 100"), source: "history" }], ru_check_failed: false, purchases_error: null, source_udid: null });
    await flush();
    expect(document.querySelector(".hx-msg")?.textContent ?? "").not.toContain("новых 1");

    // NEW-06: truncated group (65 > 60) shows total selectable count in button
    const groupBtn = document.querySelector<HTMLButtonElement>('section[data-group="buy"] .gacts .link')!;
    expect(groupBtn.textContent).toContain("65");

    // NEW-08: onlyMissing is unchecked when purchaseIds is null (and shows failed message on purchases_error)
    document.querySelector<HTMLButtonElement>('[data-chip="history"]')!.click();
    const onlyMissing = document.querySelector<HTMLInputElement>(".history-compare input[type='checkbox']")!;
    onlyMissing.checked = true;
    currentScreen()?.onPurchases?.({
      rows: many,
      ru_check_failed: false,
      purchases_error: { code: "not_logged_in", text: "Войдите снова", retryable: false },
      purchase_ids: null,
      source_udid: null,
    });
    expect(onlyMissing.disabled).toBe(true);
    expect(onlyMissing.checked).toBe(false);
    expect(document.querySelector(".history-compare")?.textContent ?? "").toContain("не загрузились");
  });
});

describe("on-demand checks, disguised search, and simplified choose UI", () => {
  it("does not run check_owned on load, checks a clicked idle catalog row and auto-selects when owned=true", async () => {
    const uncheckedCatalog: RowDto = { ...appRow(492224193, "СберБанк Онлайн"), owned: null, source: "removed", removed_from_ru: true };
    standardBackend((cmd) => (cmd === "load_catalog_rows" ? { ...rowsForCurrentAccount(), rows: [uncheckedCatalog] } : undefined));
    await mount("choose");

    // 0 calls to check_owned on mount
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "check_owned")).toEqual([]);
    // Switch to "Удалённые из РФ" and click the idle row
    document.querySelector<HTMLButtonElement>('[data-chip="removed"]')!.click();
    const tile = document.querySelector<HTMLButtonElement>('.tile[data-id="492224193"]')!;
    expect(tile.textContent).toContain("Проверить");
    tile.click();

    const checkCalls = invokeMock.mock.calls.filter(([cmd]) => cmd === "check_owned");
    expect(checkCalls).toHaveLength(1);
    expect(checkCalls[0][1]).toEqual({ trackIds: [492224193], recheck: false });
    expect(document.querySelector('.tile[data-id="492224193"]')?.textContent).toContain("Проверяем…");

    currentScreen()?.onOwned?.({ track_id: 492224193, owned: true, error: null, available_version: "16.0", install_state: "not_installed" });
    const updatedTile = document.querySelector<HTMLButtonElement>('.tile[data-id="492224193"]')!;
    expect(updatedTile.textContent).toContain("Куплено");
    expect(updatedTile.getAttribute("aria-pressed")).toBe("true");
    // Direct start buttons are visible immediately without intermediate review screen
    expect(button("Только скачать 1").hidden).toBe(false);
  });

  it("auto-checks <= 6 idle search hits and skips > 6 idle search hits", async () => {
    const eight = Array.from({ length: 8 }, (_, i) => ({
      ...appRow(700 + i, i < 7 ? `Банк Клон ${i}` : "Другой"),
      owned: null,
      source: "removed" as const,
      removed_from_ru: true,
    }));
    standardBackend((cmd) => {
      if (cmd === "load_catalog_rows") return { ...rowsForCurrentAccount(), rows: eight };
      if (cmd === "search_store") return [];
      return undefined;
    });
    await mount("choose");
    vi.useFakeTimers();
    try {
      const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
      // 7 idle hits -> > 6 -> no auto-check
      search.value = "Банк";
      search.dispatchEvent(new Event("input", { bubbles: true }));
      await vi.advanceTimersByTimeAsync(600);
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "check_owned")).toEqual([]);

      // 1 idle hit -> <= 6 -> auto-checks only that hit
      search.value = "Другой";
      search.dispatchEvent(new Event("input", { bubbles: true }));
      await vi.advanceTimersByTimeAsync(600);
      const calls = invokeMock.mock.calls.filter(([cmd]) => cmd === "check_owned");
      expect(calls).toHaveLength(1);
      expect(calls[0][1]).toEqual({ trackIds: [707], recheck: false });
    } finally {
      vi.useRealTimers();
    }
  });

  it("caches search_store responses within session", async () => {
    standardBackend((cmd) => (cmd === "search_store" ? [{ ...appRow(888, "Store Hit"), source: "store" }] : undefined));
    await mount("choose");
    vi.useFakeTimers();
    try {
      const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
      search.value = "storehit";
      search.dispatchEvent(new Event("input", { bubbles: true }));
      await vi.advanceTimersByTimeAsync(300);
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "search_store")).toHaveLength(1);

      search.value = "";
      search.dispatchEvent(new Event("input", { bubbles: true }));
      search.value = "storehit";
      search.dispatchEvent(new Event("input", { bubbles: true }));
      await vi.advanceTimersByTimeAsync(300);
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "search_store")).toHaveLength(1);
      expect(visibleAppNames()).toContain("Store Hit");
    } finally {
      vi.useRealTimers();
    }
  });

  it("filters disguised clones by brand chips, removed toggle, bundle_id, layout, and history date sort", async () => {
    const clone: RowDto = { ...appRow(901, "Toastmas"), aliases: ["Т-Банк (Тинькофф)"], disguised: true, removed_from_ru: true, owned: true, purchased_at: "2024-04-14", source: "history" };
    const byBundle: RowDto = { ...appRow(902, "Green Vault"), bundle_id: "ru.sberbank.clone", removed_from_ru: true, owned: true, purchased_at: "2023-01-10", source: "history" };
    const normal: RowDto = { ...appRow(903, "Telegram"), removed_from_ru: false, owned: true, source: "purchase" };
    standardBackend((cmd) => (cmd === "load_catalog_rows" ? { rows: [normal], history_rows: [byBundle, clone], ru_check_failed: false, purchases_error: null, source_udid: null } : undefined));
    await mount("choose");

    // Toggle "Только удалённые из App Store"
    button("Только удалённые из App Store").click();
    expect(visibleAppNames()).toEqual(["Green Vault", "Toastmas"]);
    expect(document.body.textContent).toContain("Т-Банк (Тинькофф)");

    // Filter by T-Bank brand chip
    button("Т-Банк").click();
    expect(visibleAppNames()).toEqual(["Toastmas"]);
    button("Т-Банк").click();

    // Wrong keyboard layout "c,th" finds bundle_id "ru.sberbank.clone"
    const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
    search.value = "c,th";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    expect(visibleAppNames()).toEqual(["Green Vault"]);

    // History section defaults to newest-first date sort ("Сначала новые") and toggles to name sort
    search.value = "";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    document.querySelector<HTMLButtonElement>('[data-chip="history"]')!.click();
    expect(visibleAppNames()).toEqual(["Toastmas", "Green Vault"]);
    button("Сначала новые").click();
    expect(visibleAppNames()).toEqual(["Green Vault", "Toastmas"]);
  });

  it("adds App Store URL directly from main search bar on Enter", async () => {
    standardBackend((cmd, args) => {
      if (cmd === "links_in_text") return [492224193];
      if (cmd === "add_by_link") return { ...appRow(492224193, `Linked ${args?.link}`), source: "link" };
      return undefined;
    });
    await mount("choose");
    const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
    search.value = "https://apps.apple.com/ru/app/id492224193";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    search.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await flush();

    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "add_by_link")).toHaveLength(1);
    expect(visibleAppNames()).toContain("Linked https://apps.apple.com/ru/app/id492224193");
  });

  it("homeIconPicker matches local purchases/history without calling lookup_icon", async () => {
    state.phones = [phone];
    state.withPhone = false;
    const localHistory: RowDto = { ...appRow(555, "My Disguised Clone"), bundle_id: "ru.bank.clone", source: "history" };
    standardBackend((cmd) => {
      if (cmd === "load_catalog_rows") return { rows: [], history_rows: [localHistory], ru_check_failed: false, purchases_error: null, source_udid: null };
      if (cmd === "home_screen_apps") return [{ bundle_id: "ru.bank.clone", name: "Disguised Icon" }];
      return undefined;
    });
    await mount("choose");
    button("Где ещё искать?").click();
    button("Значки с iPhone").click();
    await flush();
    document.querySelector<HTMLButtonElement>("dialog.home-icons .icon-choice")!.click();
    await flush();

    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "lookup_icon")).toEqual([]);
    expect(visibleAppNames()).toContain("My Disguised Clone");
  });

  it("shows Проверь ID button and empty-state CTA for unknown numeric App ID", async () => {
    standardBackend((cmd, args) => {
      if (cmd === "links_in_text") return [417281773];
      if (cmd === "add_by_link") return { ...appRow(417281773, `Авито (${args?.link})`), source: "link" };
      return undefined;
    });
    await mount("choose");
    const search = document.querySelector<HTMLInputElement>('input[type="search"]')!;
    search.value = "417281773";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    await flush();

    const searchAddBtn = document.querySelector<HTMLButtonElement>(".search-add-btn")!;
    expect(searchAddBtn.hidden).toBe(false);
    expect(searchAddBtn.textContent).toBe("Проверить ID");

    const emptyCheckBtn = button("Проверить ID 417281773 в моём Apple ID");
    emptyCheckBtn.click();
    await flush();

    expect(invokeMock.mock.calls.some(([cmd, a]) => cmd === "add_by_link" && (a as { link?: string })?.link === "417281773")).toBe(true);
    expect(visibleAppNames()).toContain("Авито (417281773)");
  });

  it("imports Apple Privacy CSV/ZIP into history and persists across state.history", async () => {
    const imported = { ...appRow(417281773, "Авито"), source: "history" as const, purchased_at: "2022-04-14" };
    let emptyCall = false;
    standardBackend((cmd) => {
      if (cmd === "pick_privacy_history") {
        return emptyCall ? { rows: [], found: 0, added: 0 } : { rows: [imported], found: 1, added: 1 };
      }
      return undefined;
    });
    await mount("choose");
    button("Где ещё искать?").click();

    emptyCall = true;
    button("Выбрать CSV или ZIP").click();
    await flush();
    expect(document.body.textContent).toContain("В выбранном файле не нашлось приложений iPhone");

    emptyCall = false;
    button("Выбрать CSV или ZIP").click();
    await flush();

    expect(state.history?.rows.map((r) => r.track_id)).toContain(417281773);
    expect(document.querySelector('[data-chip="history"] .n')?.textContent).toBe("1");
    button("К поиску").click();
    document.querySelector<HTMLButtonElement>('[data-chip="history"]')!.click();
    expect(visibleAppNames()).toContain("Авито");
  });

  it("shows offloaded badge and Сгруженные filter on На iPhone chip", async () => {
    state.phones = [phone];
    state.withPhone = true;
    const offloaded: RowDto = { ...appRow(417281773, "Авито"), offloaded: true, installed_version: null };
    const normal: RowDto = { ...appRow(310633997, "WhatsApp"), installed_version: "25.1" };
    standardBackend((cmd) => {
      if (cmd === "load_catalog_rows") return { rows: [offloaded, normal], ru_check_failed: false, purchases_error: null, source_udid: null };
      if (cmd === "installed_apps") {
        return [
          { bundle_id: "ru.avito.app", name: "Авито", version: "10.0", item_id: 417281773, is_placeholder: true },
          { bundle_id: "net.whatsapp.WhatsApp", name: "WhatsApp", version: "25.1", item_id: 310633997, is_placeholder: false },
        ];
      }
      return undefined;
    });
    await mount("choose");
    expect(document.querySelector(".badge-offloaded")?.textContent).toBe("Сгружено ☁️");

    document.querySelector<HTMLButtonElement>('[data-chip="phone"]')!.click();
    expect(visibleAppNames()).toEqual(["Сгружено ☁️Авито", "WhatsApp"]);

    const filterBtn = button("Сгруженные ☁️");
    expect(filterBtn.hidden).toBe(false);
    filterBtn.click();
    expect(visibleAppNames()).toEqual(["Сгружено ☁️Авито"]);
  });

  it("loads yearly commerce history directly and falls back to web login on auth_fallback", async () => {
    const zvuk = { ...appRow(833449999, "Звук"), source: "history" as const, purchased_at: "2021-06-15" };
    let fallbackMode = false;
    standardBackend((cmd, args) => {
      if (cmd === "fetch_account_history") {
        if (fallbackMode) {
          return { rows: [], found: 0, added: 0, years_from: 2008, years_to: 2026, auth_fallback: true };
        }
        return {
          rows: [zvuk],
          found: 1,
          added: 1,
          years_from: (args as { full?: boolean })?.full ? 2008 : 2021,
          years_to: 2026,
          auth_fallback: false,
        };
      }
      return undefined;
    });
    await mount("choose");
    button("Где ещё искать?").click();

    fallbackMode = true;
    button("Загрузить быстро").click();
    await flush();
    expect(document.body.textContent).toContain("Apple попросил подтвердить вход на странице истории");
    expect(document.querySelector<HTMLElement>("#history-steps")?.hidden).toBe(false);

    fallbackMode = false;
    button("Загрузить быстро").click();
    await flush();
    expect(state.history?.rows.map((r) => r.track_id)).toContain(833449999);
    expect(document.body.textContent).toContain("2021–2026");
    expect(button("Обновить с 2008").hidden).toBe(false);
    button("К поиску").click();
    document.querySelector<HTMLButtonElement>('[data-chip="history"]')!.click();
    expect(visibleAppNames()).toContain("Звук");
  });
});
