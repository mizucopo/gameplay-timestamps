// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { element } from "../src/lib/dom.js";

vi.mock("@tauri-apps/api/app", () => ({ getVersion: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ onCloseRequested: vi.fn() }),
}));

beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers();
  document.body.innerHTML = new DOMParser().parseFromString(
    readFileSync("settings.html", "utf-8"),
    "text/html",
  ).body.innerHTML;
});

afterEach(() => vi.useRealTimers());

it("shows the running version even if settings cannot be read", async () => {
  vi.mocked(getVersion).mockResolvedValueOnce("3.12.4");
  vi.mocked(invoke).mockRejectedValueOnce(new Error("Settings unavailable"));
  await import("../src/settings.js");
  await vi.advanceTimersByTimeAsync(0);
  const version = element("settings-version", HTMLElement);
  expect(version.hidden).toBe(false);
  expect(version.textContent).toBe("バージョン 3.12.4");
  expect(element("settings-status", HTMLElement).textContent).toBe("Settings unavailable");
});

it("restores search settings without exposing keys and saves edits and removals independently", async () => {
  vi.mocked(getVersion).mockRejectedValueOnce(new Error("Version unavailable"));
  const ipc = vi.mocked(invoke);
  ipc.mockResolvedValueOnce({
    braveKeySet: true,
    tavilyKeySet: false,
    searchCommand: "/old/search",
    errors: {},
  });
  await import("../src/settings.js");
  await vi.advanceTimersByTimeAsync(0);
  expect(element("settings-version", HTMLElement).hidden).toBe(true);
  const brave = element("brave-key", HTMLInputElement);
  const tavily = element("tavily-key", HTMLInputElement);
  const command = element("search-command", HTMLInputElement);
  expect(brave.type).toBe("password");
  expect(tavily.type).toBe("password");
  expect(brave.value).toBe("");
  expect(brave.placeholder).toBe("••••••••");
  expect(tavily.placeholder).toBe("未設定");
  expect(command.value).toBe("/old/search");

  brave.value = "new-brave";
  brave.dispatchEvent(new Event("input"));
  tavily.value = "new-tavily";
  tavily.dispatchEvent(new Event("input"));
  ipc.mockResolvedValueOnce("/new/search");
  element("browse-search-command", HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc).toHaveBeenCalledWith("choose_tool", { field: "searchCommand" });
  expect(ipc).toHaveBeenCalledWith("update_setting", { field: "braveKey", value: "new-brave" });
  expect(ipc).toHaveBeenCalledWith("update_setting", { field: "tavilyKey", value: "new-tavily" });
  expect(ipc).toHaveBeenCalledWith("update_setting", {
    field: "searchCommand",
    value: "/new/search",
  });
  expect(tavily.placeholder).toBe("••••••••");

  for (const input of [brave, tavily, command]) {
    element(`clear-${input.id}`, HTMLButtonElement).click();
    expect(input.value).toBe("");
  }
  await vi.advanceTimersByTimeAsync(500);
  for (const field of ["braveKey", "tavilyKey", "searchCommand"]) {
    expect(ipc).toHaveBeenCalledWith("update_setting", { field, value: "" });
  }
  expect(brave.placeholder).toBe("未設定");
  expect(tavily.placeholder).toBe("未設定");
});
