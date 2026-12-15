import { beforeEach, describe, expect, it, vi } from "vitest";
import type { PhoneAccountDto } from "../types";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { invoke } from "@tauri-apps/api/core";
import { state } from "../app";
import { checkAccount } from "./phone";

const invokeMock = vi.mocked(invoke);
const phone = {
  udid: "UDID-1",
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

beforeEach(() => {
  invokeMock.mockReset();
  state.account = { email: "a@example.com", name: "A" };
  state.phones = [phone];
  state.accountMatch = null;
  state.sameAppleId = null;
});

describe("deferred phone account identity", () => {
  it("applies a current result with matching UDID and checked_for", async () => {
    invokeMock.mockImplementation(async () => ({ kind: "same", checked_for: "a@example.com" }));

    const result = await checkAccount(phone.udid);

    expect(result).toEqual({ kind: "same", checked_for: "a@example.com" });
    expect(state.accountMatch).toEqual({ udid: phone.udid, m: { kind: "same", checked_for: "a@example.com" } });
    expect(state.sameAppleId).toBe(true);
  });

  it("does not apply A after the account changes to B on the same phone", async () => {
    const a = deferred<PhoneAccountDto>();
    invokeMock.mockReturnValueOnce(a.promise);
    const checking = checkAccount(phone.udid);

    state.account = { email: "b@example.com", name: "B" };
    state.accountMatch = null;
    state.sameAppleId = null;
    a.resolve({ kind: "same", checked_for: "a@example.com" });

    expect(await checking).toBeNull();
    expect(state.accountMatch).toBeNull();
    expect(state.sameAppleId).toBeNull();
  });

  it("late A cannot overwrite B after a same-UDID check event", async () => {
    const a = deferred<PhoneAccountDto>();
    const b = deferred<PhoneAccountDto>();
    invokeMock.mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
    const checkingA = checkAccount(phone.udid);

    state.account = { email: "b@example.com", name: "B" };
    state.accountMatch = null;
    state.sameAppleId = null;
    const checkingB = checkAccount(phone.udid);
    b.resolve({ kind: "different", phone_masked: "ow***@example.com", checked_for: "b@example.com" });
    expect(await checkingB).toMatchObject({ kind: "different", checked_for: "b@example.com" });

    a.resolve({ kind: "same", checked_for: "a@example.com" });
    expect(await checkingA).toBeNull();
    expect(state.accountMatch).toMatchObject({ udid: phone.udid, m: { kind: "different", checked_for: "b@example.com" } });
    expect(state.sameAppleId).toBeNull();
  });

  it("rejects a response whose checked_for does not match the captured account", async () => {
    invokeMock.mockImplementation(async () => ({ kind: "same", checked_for: "b@example.com" }));

    expect(await checkAccount(phone.udid)).toBeNull();
    expect(state.accountMatch).toBeNull();
    expect(state.sameAppleId).toBeNull();
  });
});
