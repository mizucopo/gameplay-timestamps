// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { element } from "../src/lib/dom.js";

vi.mock("@tauri-apps/api/app", () => ({ getVersion: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

Object.defineProperties(HTMLDialogElement.prototype, {
  showModal: {
    value(this: HTMLDialogElement) {
      this.open = true;
    },
  },
  close: {
    value(this: HTMLDialogElement) {
      this.open = false;
      // A real dialog queues close after the activating click finishes.
      queueMicrotask(() => this.dispatchEvent(new Event("close")));
    },
  },
});

async function openDialog() {
  const { openSettings, settingsDialog } = await import("../src/settings.js");
  openSettings.click();
  await vi.advanceTimersByTimeAsync(0);
  return settingsDialog;
}

function change(id: string, value: string) {
  const field = element(id, HTMLInputElement);
  field.value = value;
  field.dispatchEvent(new Event("input"));
}

beforeEach(() => {
  vi.resetModules();
  vi.resetAllMocks();
  vi.mocked(getVersion).mockResolvedValue("3.12.4");
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "check_gpu_assist" ? { available: true } : undefined,
  );
  vi.useFakeTimers();
  document.body.innerHTML = new DOMParser().parseFromString(
    readFileSync("index.html", "utf-8"),
    "text/html",
  ).body.innerHTML;
});

afterEach(() => vi.useRealTimers());

it("shows the running version even if settings cannot be read", async () => {
  vi.mocked(getVersion).mockResolvedValueOnce("3.12.4");
  vi.mocked(invoke).mockRejectedValueOnce(new Error("Settings unavailable"));
  await openDialog();
  const version = document.querySelector<HTMLElement>(".gui-version")!;
  expect(version.hidden).toBe(false);
  expect(version.textContent).toBe("v3.12.4");
  expect(element("settings-status", HTMLElement).textContent).toBe("Settings unavailable");
});

it("associates the focusable search help with both Brave controls", async () => {
  await openGpuSettings(false);
  const help = document.querySelector<HTMLButtonElement>("#search-heading button")!;
  help.focus();
  expect(document.activeElement).toBe(help);
  const hint = element(help.getAttribute("aria-describedby")!, HTMLElement);
  expect(hint.textContent).toBe(
    "解析時はゲーム名と検索語を送信します。疎通確認は「brave」の検索1回分を消費します。",
  );
  for (const id of ["brave-key", "check-brave-key"]) {
    expect(element(id, HTMLElement).getAttribute("aria-describedby")?.split(" ")).toContain(
      hint.id,
    );
  }
});

it.each(["×", "Escape"])(
  "keeps settings open during a save started by %s and after failure",
  async (action) => {
    await openGpuSettings(false);
    const { settingsDialog, openSettings } = await import("../src/settings.js");
    let rejectSave!: (error: Error) => void;
    const save = new Promise<void>((_, reject) => {
      rejectSave = reject;
    });
    vi.mocked(invoke).mockReturnValueOnce(save);
    change("analysis-model", "pending");
    const close = settingsDialog.querySelector<HTMLButtonElement>(".gui-close")!;
    if (action === "×") {
      close.click();
    } else {
      expect(settingsDialog.dispatchEvent(new Event("cancel", { cancelable: true }))).toBe(false);
    }
    await vi.advanceTimersByTimeAsync(0);
    expect(invoke).toHaveBeenCalledWith("update_setting", {
      field: "analysisModel",
      value: "pending",
    });
    expect(settingsDialog.open).toBe(true);
    // A second native close request can be non-cancelable until the user interacts again.
    expect(settingsDialog.getAttribute("closedby")).toBe("none");
    rejectSave(new Error("保存失敗"));
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsDialog.open).toBe(true);
    expect(settingsDialog.getAttribute("closedby")).not.toBe("none");
    expect(element("analysis-model-error", HTMLElement).textContent).toBe("保存失敗");
    vi.mocked(invoke).mockResolvedValueOnce(undefined);
    change("analysis-model", "retry");
    close.click();
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsDialog.open).toBe(false);
    vi.mocked(invoke).mockResolvedValueOnce({
      gpuAssist: false,
      analysisModel: "retry",
      errors: {},
    });
    openSettings.click();
    await vi.advanceTimersByTimeAsync(0);
    expect(settingsDialog.getAttribute("closedby")).not.toBe("none");
    expect(element("analysis-model", HTMLInputElement).value).toBe("retry");
  },
);

it("leaves untouched masks alone and deletes only an explicitly cleared key", async () => {
  vi.mocked(getVersion).mockRejectedValueOnce(new Error("Version unavailable"));
  const ipc = vi.mocked(invoke).mockResolvedValueOnce({
    gpuAssist: false,
    braveKeySet: true,
    geminiKeySet: true,
    analysisKeySet: true,
    errors: {},
  });
  const dialog = await openDialog();
  expect(document.querySelector<HTMLElement>(".gui-version")!.hidden).toBe(true);
  const brave = element("brave-key", HTMLInputElement);
  expect(brave.type).toBe("password");
  expect(brave.value).toBe("");
  expect(brave.placeholder).toBe("••••••••");
  brave.focus();
  brave.dispatchEvent(new CompositionEvent("compositionend", { data: "" }));
  brave.blur();
  change("analysis-model", "test");
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc.mock.calls.slice(2)).toEqual([
    ["update_setting", { field: "analysisModel", value: "test" }],
  ]);
  brave.dispatchEvent(new KeyboardEvent("keydown", { key: "Backspace" }));
  change("gemini-key", "replacement");
  await vi.advanceTimersByTimeAsync(500);
  expect(brave.placeholder).toBe("未設定");
  change("gemini-key", "");
  dialog.dispatchEvent(new Event("cancel", { cancelable: true }));
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc.mock.calls.slice(3)).toEqual([
    ["update_setting", { field: "braveKey", value: "" }],
    ["update_setting", { field: "geminiKey", value: "replacement" }],
    ["update_setting", { field: "geminiKey", value: "" }],
  ]);
  expect(dialog.open).toBe(false);
});

it("allows retrying a failed deletion of a masked key", async () => {
  const ipc = vi.mocked(invoke).mockResolvedValueOnce({ braveKeySet: true, errors: {} });
  await openDialog();
  const key = element("brave-key", HTMLInputElement);
  ipc.mockRejectedValueOnce(new Error("削除失敗"));
  key.dispatchEvent(new KeyboardEvent("keydown", { key: "Delete" }));
  await vi.advanceTimersByTimeAsync(500);
  expect(key.placeholder).toBe("••••••••");
  expect(element("brave-key-error", HTMLElement).textContent).toBe("削除失敗");
  key.dispatchEvent(new KeyboardEvent("keydown", { key: "Backspace" }));
  await vi.advanceTimersByTimeAsync(500);
  expect(key.placeholder).toBe("未設定");
  expect(element("brave-key-result", HTMLElement).hidden).toBe(true);
  expect(element("check-brave-key", HTMLButtonElement).disabled).toBe(true);
});

it("flushes edits before testing credentials and ignores stale results after editing the URL", async () => {
  const ipc = vi.mocked(invoke);
  await openGpuSettings(false);
  let finish!: (value: string) => void;
  ipc
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce(undefined)
    .mockReturnValueOnce(
      new Promise<string>((resolve) => {
        finish = resolve;
      }),
    );
  change("analysis-base", "http://localhost:8100/v1");
  change("analysis-key", "secret");
  element("check-analysis-key", HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc.mock.calls.slice(2)).toEqual([
    ["update_setting", { field: "analysisBase", value: "http://localhost:8100/v1" }],
    ["update_setting", { field: "analysisKey", value: "secret" }],
    ["check_setting", { field: "analysisKey", value: null }],
  ]);
  change("analysis-base", "http://localhost:8200/v1");
  finish("古い結果");
  await vi.advanceTimersByTimeAsync(0);
  expect(element("analysis-key-result", HTMLElement).textContent).toBe("未確認");
  expect(element("analysis-key", HTMLInputElement).getAttribute("aria-invalid")).toBe("false");
  document.querySelector<HTMLButtonElement>(".gui-close")!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(element("analysis-key", HTMLInputElement).value).toBe("");
});

const credentials = [
  { field: "braveKey", id: "brave-key" },
  { field: "geminiKey", id: "gemini-key" },
  { field: "analysisKey", id: "analysis-key" },
];

it.each(credentials)("checks $field only on demand and resets on reopen", async ({ field, id }) => {
  const saved = { [`${field}Set`]: true, errors: {} };
  const ipc = vi.mocked(invoke).mockResolvedValueOnce(saved);
  const dialog = await openDialog();
  const key = element(id, HTMLInputElement);
  const result = element(`${id}-result`, HTMLElement);
  const check = element(`check-${id}`, HTMLButtonElement);
  function expectUnchecked() {
    expect(key.type).toBe("password");
    expect(key.value).toBe("");
    expect(key.placeholder).toBe("••••••••");
    expect(result.textContent).toBe("未確認");
    expect(key.getAttribute("aria-invalid")).toBe("false");
    expect(check.disabled).toBe(false);
  }
  expectUnchecked();
  expect(ipc.mock.calls.map(([name]) => name)).toEqual(["read_settings", "check_gpu_assist"]);
  ipc.mockRejectedValueOnce(new Error("接続できません"));
  check.click();
  expect(result.textContent).toBe("確認中…");
  expect(check.disabled).toBe(true);
  expect(key.getAttribute("aria-invalid")).toBe("false");
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc).toHaveBeenCalledWith("check_setting", { field, value: null });
  expect(result.textContent).toBe("接続できません");
  expect(key.getAttribute("aria-invalid")).toBe("true");
  ipc.mockResolvedValueOnce("接続できました");
  check.click();
  expect(key.getAttribute("aria-invalid")).toBe("false");
  await vi.advanceTimersByTimeAsync(0);
  expect(key.getAttribute("aria-invalid")).toBe("false");
  expect(result.textContent).toBe("接続できました");

  dialog.querySelector<HTMLButtonElement>(".gui-close")!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(dialog.open).toBe(false);
  ipc.mockResolvedValueOnce(saved);
  await openDialog();
  expectUnchecked();
  expect(ipc.mock.calls.slice(2).map(([name]) => name)).toEqual([
    "check_setting",
    "check_setting",
    "read_settings",
    "check_gpu_assist",
  ]);
});

it.each(credentials)("preserves $field storage errors until edited", async ({ field, id }) => {
  const ipc = vi.mocked(invoke).mockResolvedValueOnce({ errors: { [field]: "読込失敗" } });
  await openDialog();
  const key = element(id, HTMLInputElement);
  const check = element(`check-${id}`, HTMLButtonElement);
  const error = element(`${id}-error`, HTMLElement);
  expect(error.textContent).toBe("読込失敗");
  expect(key.getAttribute("aria-invalid")).toBe("true");
  expect(check.disabled).toBe(field !== "analysisKey");
  ipc.mockRejectedValueOnce(new Error("保存失敗"));
  change(id, "replacement");
  expect(key.getAttribute("aria-invalid")).toBe("false");
  check.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc.mock.calls.map(([name]) => name)).toEqual([
    "read_settings",
    "check_gpu_assist",
    "update_setting",
  ]);
  expect(error.textContent).toBe("保存失敗");
  expect(key.getAttribute("aria-invalid")).toBe("true");
  change(id, "");
  expect(error.hidden).toBe(true);
  expect(element(`${id}-result`, HTMLElement).hidden).toBe(true);
  expect(key.getAttribute("aria-invalid")).toBe("false");
  expect(check.disabled).toBe(field !== "analysisKey");
});

it.each(credentials)("ignores a stale $field failure after editing", async ({ field, id }) => {
  const ipc = vi.mocked(invoke).mockResolvedValueOnce({ [`${field}Set`]: true, errors: {} });
  await openDialog();
  let rejectCheck!: (error: Error) => void;
  const pending = new Promise<string>((_, reject) => {
    rejectCheck = reject;
  });
  ipc.mockReturnValueOnce(pending);
  element(`check-${id}`, HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc).toHaveBeenCalledWith("check_setting", { field, value: null });
  change(id, "replacement");
  rejectCheck(new Error("古い結果"));
  await vi.advanceTimersByTimeAsync(0);
  expect(element(`${id}-result`, HTMLElement).textContent).toBe("未確認");
  expect(element(id, HTMLInputElement).getAttribute("aria-invalid")).toBe("false");
});

it("checks each current tool path without saving or replacing it", async () => {
  const ipc = vi
    .mocked(invoke)
    .mockResolvedValueOnce({ gpuAssist: false, ffmpegPath: "/tools/ffmpeg", errors: {} });
  await openDialog();
  ipc.mockResolvedValueOnce("指定パスで実行できました").mockRejectedValueOnce("自動検出に失敗");
  element("check-ffmpeg-path", HTMLButtonElement).click();
  element("check-ffprobe-path", HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc.mock.calls.slice(2)).toEqual([
    ["check_setting", { field: "ffmpegPath", value: "/tools/ffmpeg" }],
    ["check_setting", { field: "ffprobePath", value: "" }],
  ]);
  expect(element("ffmpeg-path-result", HTMLElement).textContent).toBe("指定パスで実行できました");
  expect(element("ffprobe-path-result", HTMLElement).textContent).toBe("自動検出に失敗");
  expect(element("ffmpeg-path", HTMLInputElement).value).toBe("/tools/ffmpeg");
  expect(element("ffprobe-path", HTMLInputElement).value).toBe("");
});

it("cancels the deletion confirmation before closing settings and shows save failures", async () => {
  const ipc = vi.mocked(invoke);
  await openGpuSettings(false);
  const dialog = element("settings-dialog", HTMLDialogElement);
  ipc.mockResolvedValueOnce({ videoId: 1, videoName: "test.mp4" });
  element("delete-autosaves", HTMLButtonElement).click();
  await vi.advanceTimersByTimeAsync(0);
  const nested = document.querySelector<HTMLDialogElement>("dialog.gui-confirm[open]")!;
  expect(nested.open).toBe(true);
  expect(nested.textContent).toContain("開いている「test.mp4」の作業内容は残ります。");
  const { dismissSettings } = await import("../src/settings.js");
  void dismissSettings();
  expect(nested.open).toBe(false);
  expect(dialog.open).toBe(true);
  expect(ipc.mock.calls.map(([name]) => name)).toEqual([
    "read_settings",
    "check_gpu_assist",
    "plan_autosave_deletion",
  ]);
  ipc.mockRejectedValueOnce(new Error("保存失敗"));
  change("analysis-model", "test");
  dialog.dispatchEvent(new Event("cancel", { cancelable: true }));
  await vi.advanceTimersByTimeAsync(0);
  expect(dialog.open).toBe(true);
  expect(element("analysis-model-error", HTMLElement).textContent).toBe("保存失敗");
  document.querySelector<HTMLButtonElement>(".gui-close")!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(dialog.open).toBe(false);
});

it("only deletes saved work on explicit confirmation and preserves the active video", async () => {
  await openGpuSettings(false);
  const ipc = vi.mocked(invoke);
  const remove = element("delete-autosaves", HTMLButtonElement);
  for (const proceed of [false, true]) {
    ipc.mockResolvedValueOnce({ videoId: 8, videoName: "active.mp4" });
    remove.click();
    await vi.advanceTimersByTimeAsync(0);
    const dialog = document.querySelector<HTMLDialogElement>("dialog.gui-confirm[open]")!;
    // The browser needs a focusable opener to return to on dismissal.
    expect(remove.disabled).toBe(false);
    remove.click();
    expect(ipc.mock.calls.filter(([name]) => name === "plan_autosave_deletion")).toHaveLength(
      proceed ? 2 : 1,
    );
    const actions = dialog.querySelectorAll("button");
    expect(actions[0]!.autofocus).toBe(true);
    expect(actions[1]!.classList.contains("gui-danger")).toBe(true);
    if (proceed) ipc.mockResolvedValueOnce({ deleted: 2, failed: 0 });
    actions[proceed ? 1 : 0]!.click();
    await vi.advanceTimersByTimeAsync(0);
    expect(dialog.isConnected).toBe(false);
    expect(remove.disabled).toBe(false);
    expect(ipc.mock.calls.filter(([name]) => name === "delete_autosaves")).toEqual(
      proceed ? [["delete_autosaves", { videoId: 8 }]] : [],
    );
  }
  expect(element("settings-dialog", HTMLDialogElement).open).toBe(true);
});

async function openGpuSettings(gpuAssist: boolean | null): Promise<HTMLInputElement> {
  vi.mocked(invoke).mockResolvedValueOnce({ gpuAssist, errors: {} });
  await openDialog();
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
  expect(gpu.checked).toBe(false);
  expect(gpu.disabled).toBe(true);
  finish({ available: true, reason: "VideoToolbox" });
  await vi.advanceTimersByTimeAsync(500);
  expect(gpu.disabled).toBe(false);
  expect(gpu.checked).toBe(true);
  expect(vi.mocked(invoke).mock.calls).toEqual([["read_settings"], ["check_gpu_assist"]]);
});

it.each([true, false, null])("locks GPU off when unavailable with preference %s", async (saved) => {
  const finish = holdGpuCheck();
  const gpu = await openGpuSettings(saved);
  finish({ available: false, reason: "非対応" });
  await vi.advanceTimersByTimeAsync(0);
  expect(gpu.disabled).toBe(true);
  gpu.click();
  await vi.advanceTimersByTimeAsync(500);
  expect(gpu.checked).toBe(false);
  expect(vi.mocked(invoke).mock.calls).toEqual([["read_settings"], ["check_gpu_assist"]]);
});

it("keeps manual off selectable when available and saves both directions", async () => {
  const gpu = await openGpuSettings(false);
  expect(gpu.checked).toBe(false);
  expect(gpu.disabled).toBe(false);
  for (const enabled of [true, false]) {
    gpu.click();
    await vi.advanceTimersByTimeAsync(500);
    expect(gpu.checked).toBe(enabled);
    expect(invoke).toHaveBeenCalledWith("update_setting", {
      field: "gpuAssist",
      value: String(enabled),
    });
  }
});

it("locks GPU off on check failure and restores the preference after correcting the path", async () => {
  const ipc = vi.mocked(invoke).mockRejectedValue(new Error("確認失敗"));
  const gpu = await openGpuSettings(true);
  expect(gpu.disabled).toBe(true);
  expect(gpu.checked).toBe(false);
  ipc.mockResolvedValueOnce(undefined).mockResolvedValueOnce({ available: true });
  change("ffmpeg-path", "/tools/ffmpeg");
  await vi.advanceTimersByTimeAsync(500);
  expect(gpu.disabled).toBe(false);
  expect(gpu.checked).toBe(true);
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
  expect(gpu.disabled).toBe(true);
  expect(ipc.mock.calls.map(([command]) => command)).toEqual([
    "read_settings",
    "check_gpu_assist",
    "update_setting",
    "update_setting",
    "check_gpu_assist",
  ]);
});

it("restores the saved selection when a manual edit cannot be written", async () => {
  const ipc = vi.mocked(invoke);
  const gpu = await openGpuSettings(true);
  expect(gpu.checked).toBe(true);
  ipc.mockRejectedValueOnce(new Error("保存失敗"));
  gpu.click();
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc).toHaveBeenCalledWith("update_setting", { field: "gpuAssist", value: "false" });
  expect(gpu.checked).toBe(true);
  expect(element("gpu-assist-error", HTMLElement).textContent).toBe("保存失敗");
});
