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
  vi.resetAllMocks();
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
    gpuAssist: false,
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

async function openGpuSettings(gpuAssist: boolean | null): Promise<HTMLInputElement> {
  vi.mocked(getVersion).mockResolvedValue("3.12.4");
  vi.mocked(invoke).mockResolvedValueOnce({ gpuAssist, errors: {} });
  await import("../src/settings.js");
  await vi.advanceTimersByTimeAsync(0);
  return element("gpu-assist", HTMLInputElement);
}

function holdGpuCheck() {
  let finish!: (value: unknown) => void;
  const check = new Promise((resolve) => {
    finish = resolve;
  });
  vi.mocked(invoke).mockReturnValue(check);
  return finish;
}

it("uses a completed GPU check as the initial value without saving it", async () => {
  const finish = holdGpuCheck();
  const gpu = await openGpuSettings(null);
  const status = element("gpu-assist-status", HTMLElement);
  expect(gpu.checked).toBe(false);
  expect(status.textContent).toContain("確認中");
  finish({ available: true, reason: "VideoToolbox" });
  await vi.advanceTimersByTimeAsync(500);
  expect(gpu.checked).toBe(true);
  expect(status.textContent).toBe("利用可能 · 初期オン · VideoToolbox");
  expect(vi.mocked(invoke).mock.calls).toEqual([["read_settings"], ["check_gpu_assist"]]);
});

it("skips probing when off and keeps a manual on selection if GPU extraction is unavailable", async () => {
  const ipc = vi.mocked(invoke);
  const gpu = await openGpuSettings(false);
  const status = element("gpu-assist-status", HTMLElement);
  expect(gpu.checked).toBe(false);
  expect(ipc.mock.calls).toEqual([["read_settings"]]);
  ipc
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce({ available: false, reason: "非対応" });
  gpu.click();
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc).toHaveBeenCalledWith("update_setting", { field: "gpuAssist", value: "true" });
  expect(gpu.checked).toBe(true);
  expect(status.textContent).toBe("利用不可 · 手動オン · 非対応");

  ipc.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("確認に失敗"));
  element("reset-gpu-assist", HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc).toHaveBeenCalledWith("update_setting", { field: "gpuAssist", value: "" });
  expect(gpu.checked).toBe(false);
  expect(status.textContent).toBe("利用不可 · 初期オフ · 確認に失敗");
});

it("ignores stale probes after a tool edit and checks the saved pair of paths together", async () => {
  const finish = holdGpuCheck();
  const ipc = vi.mocked(invoke);
  const gpu = await openGpuSettings(null);
  ipc.mockResolvedValueOnce(undefined).mockResolvedValueOnce(undefined).mockResolvedValueOnce({
    available: false,
    reason: "非対応",
  });
  for (const id of ["ffmpeg-path", "ffprobe-path"]) {
    const path = element(id, HTMLInputElement);
    path.value = `/new/${id}`;
    path.dispatchEvent(new Event("input"));
  }
  await vi.advanceTimersByTimeAsync(500);
  finish({ available: true, reason: "VideoToolbox" });
  await vi.advanceTimersByTimeAsync(0);
  expect(gpu.checked).toBe(false);
  expect(element("gpu-assist-status", HTMLElement).textContent).toBe(
    "利用不可 · 初期オフ · 非対応",
  );
  expect(ipc.mock.calls.map(([command]) => command)).toEqual([
    "read_settings",
    "check_gpu_assist",
    "update_setting",
    "update_setting",
    "check_gpu_assist",
  ]);
});

it("restores the saved selection when a manual edit cannot be written", async () => {
  const ipc = vi.mocked(invoke).mockResolvedValue({ available: false, reason: "非対応" });
  const gpu = await openGpuSettings(true);
  expect(gpu.checked).toBe(true);
  ipc.mockRejectedValueOnce(new Error("保存失敗"));
  gpu.click();
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc).toHaveBeenCalledWith("update_setting", { field: "gpuAssist", value: "false" });
  expect(gpu.checked).toBe(true);
  expect(element("gpu-assist-error", HTMLElement).textContent).toBe("保存失敗");
});
