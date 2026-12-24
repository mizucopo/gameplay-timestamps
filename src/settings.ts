import { invoke } from "@tauri-apps/api/core";

import { confirmDialog, openSettings, settingsDialog } from "./gui.js";
import { element, errorMessage } from "./lib/dom.js";
import { composing } from "./lib/review.js";
import { SettingsSaves } from "./lib/settings-saves.js";
import { createHelp } from "./lib/tauri-gui.js";

const ids = {
  ffmpegPath: "ffmpeg-path",
  ffprobePath: "ffprobe-path",
  gpuAssist: "gpu-assist",
  analysisBase: "analysis-base",
  analysisModel: "analysis-model",
  analysisKey: "analysis-key",
  geminiKey: "gemini-key",
  braveKey: "brave-key",
} as const;

type Field = keyof typeof ids;
const toolFields = ["ffmpegPath", "ffprobePath"] as const;
type Tool = (typeof toolFields)[number];
const keyFields = ["analysisKey", "geminiKey", "braveKey"] as const;

function isKeyField(field: Field): field is (typeof keyFields)[number] {
  return keyFields.some((key) => key === field);
}

const checkFields = [...toolFields, ...keyFields];
type CheckField = (typeof checkFields)[number];

interface SettingsView {
  ffmpegPath: string | null;
  ffprobePath: string | null;
  gpuAssist: boolean | null;
  analysisBase: string | null;
  analysisModel: string | null;
  analysisKeySet: boolean;
  geminiKeySet: boolean;
  braveKeySet: boolean;
  errors: Partial<Record<Field, string>>;
}

interface AutosaveDeletionPlan {
  videoId: number | null;
  videoName: string | null;
}

interface AutosaveDeletion {
  deleted: number;
  failed: number;
}

const editor = element("editor", HTMLElement);
const settingsPanel = element("settings", HTMLElement);
export { openSettings, settingsDialog };
settingsPanel.hidden = false;
settingsDialog.id = "settings-dialog";
openSettings.id = "open-settings";
openSettings.title = "設定";
openSettings.setAttribute("aria-haspopup", "dialog");
openSettings.setAttribute("aria-controls", settingsDialog.id);

const help = createHelp(
  "解析時はゲーム名と検索語を送信します。疎通確認は「brave」の検索1回分を消費します。",
  "オンライン検索の補足",
);
element("search-heading", HTMLElement).append(help);
const hint = help.querySelector('[role="tooltip"]')!;
for (const id of ["brave-key", "check-brave-key"]) {
  const control = element(id, HTMLElement);
  control.setAttribute(
    "aria-describedby",
    [hint.id, control.getAttribute("aria-describedby")].filter(Boolean).join(" "),
  );
}

const sections = settingsPanel.querySelectorAll("fieldset");
const status = element("settings-status", HTMLElement);
const deleteAutosaves = element("delete-autosaves", HTMLButtonElement);
const deletionStatus = element("autosave-deletion-status", HTMLElement);
const gpu = input("gpuAssist");
const toolEdits = new Set<Field>();
let savedGpu: boolean | null = null;
let gpuRevision = 0;
const fields = Object.keys(ids) as Field[];
let loaded = false;
let choosingPath = false;
let closing = false;
let deletion: Promise<void> | undefined;
const saveErrors = new Set<Field>();
let failureCount = 0;
let session = 0;
const checks = new Map<Field, symbol>();
const maskedKeys = new Set<Field>();
let refreshUpdater: (() => void) | undefined;

export function setSettingsUpdaterRefresh(refresh: () => void): void {
  refreshUpdater = refresh;
}

export function settingsAreBusy(): boolean {
  return choosingPath || (settingsDialog.open && closing) || !!deletion || checks.size > 0;
}

function refreshUpdateState(): void {
  const refresh = refreshUpdater;
  if (refresh) queueMicrotask(refresh);
}

function input(field: Field): HTMLInputElement {
  return element(ids[field], HTMLInputElement);
}

function fieldError(field: Field, message: string): void {
  const error = element(`${ids[field]}-error`, HTMLElement);
  error.textContent = message;
  error.hidden = !message;
  if (message) {
    input(field).setAttribute("aria-invalid", "true");
  } else {
    input(field).removeAttribute("aria-invalid");
  }
}

function showStatus(message: string): void {
  status.textContent = message;
  status.hidden = !message;
}

function setKeyPlaceholder(field: Field, configured: boolean): void {
  const key = input(field);
  key.placeholder = configured ? "••••••••" : "未設定";
  if (configured && !key.value) {
    maskedKeys.add(field);
  } else {
    maskedKeys.delete(field);
  }
}

function setGpuAvailable(available: boolean): void {
  gpu.disabled = !available;
  gpu.checked = available && (savedGpu ?? true);
}

async function checkGpu(): Promise<void> {
  const revision = ++gpuRevision;
  setGpuAvailable(false);
  const { available } = await invoke<{ available: boolean }>("check_gpu_assist").catch(() => ({
    available: false,
  }));
  if (revision === gpuRevision) {
    setGpuAvailable(available);
  }
}

const saves = new SettingsSaves<Field>(async (field, value) => {
  try {
    await invoke("update_setting", { field, value });
    if (field === "gpuAssist") {
      savedGpu = value === "true";
    }
    if (isKeyField(field)) {
      setKeyPlaceholder(field, Boolean(value.trim()));
      if (!value && !saves.isPending(field) && !checks.has(field)) {
        resetCheck(field);
      }
    }
  } catch (error) {
    if (!saves.isPending(field)) {
      if (field === "gpuAssist" && !gpu.disabled) {
        gpu.checked = savedGpu ?? true;
      }
      failureCount += 1;
      saveErrors.add(field);
      fieldError(field, errorMessage(error));
    }
  } finally {
    // Check the saved combination only once, even when both tool paths changed together.
    if (!saves.isPending(field) && toolEdits.delete(field) && !toolEdits.size && !closing) {
      void checkGpu();
    }
  }
});

function resetCheck(field: CheckField): void {
  checks.delete(field);
  showCheck(field, "unchecked");
  refreshUpdateState();
}

// Saved keys stay in the OS store. An empty input may represent a saved key or
// a local analysis server that accepts connections without authentication.
function showCheck(
  field: CheckField,
  state: "unchecked" | "pending" | "verified" | "failed",
  message = "",
): void {
  const result = element(`${ids[field]}-result`, HTMLElement);
  const isKey = isKeyField(field);
  const configured = isKey && (maskedKeys.has(field) || !!input(field).value.trim());
  if (isKey) {
    const error = element(`${ids[field]}-error`, HTMLElement);
    input(field).setAttribute(
      "aria-invalid",
      String(!error.hidden || (configured && state !== "verified")),
    );
  }
  element(`check-${ids[field]}`, HTMLButtonElement).disabled =
    state === "pending" || (isKey && !configured && field !== "analysisKey");
  result.dataset.state = state;
  result.textContent = state === "unchecked" && configured ? "未確認" : message;
  result.hidden = !result.textContent;
}

async function check(field: CheckField): Promise<void> {
  const token = Symbol();
  checks.set(field, token);
  refreshUpdateState();
  showCheck(field, "pending", "確認中…");
  try {
    const tool = field === "ffmpegPath" || field === "ffprobePath";
    if (!tool) {
      // Read the saved credential in Rust. Never test an old key or URL after a failed edit.
      await saves.flush();
      if (checks.get(field) !== token) {
        return;
      }
      if (saveErrors.has(field) || (field === "analysisKey" && saveErrors.has("analysisBase"))) {
        throw new Error("設定のエラーを解消してから再度お試しください。");
      }
    }
    const message = await invoke<string>("check_setting", {
      field,
      value: tool ? input(field).value : null,
    });
    if (checks.get(field) === token) {
      showCheck(field, "verified", message);
    }
  } catch (error) {
    if (checks.get(field) === token) {
      showCheck(field, "failed", errorMessage(error));
    }
  } finally {
    if (checks.get(field) === token) {
      checks.delete(field);
    }
    refreshUpdateState();
  }
}

function edit(field: Field, value = input(field).value): void {
  saveErrors.delete(field);
  fieldError(field, "");
  if (field === "analysisBase") {
    resetCheck("analysisKey");
  } else if (field !== "analysisModel" && field !== "gpuAssist") {
    resetCheck(field);
  }
  if (field === "ffmpegPath" || field === "ffprobePath") {
    gpuRevision++;
    toolEdits.add(field);
    setGpuAvailable(false);
  }
  saves.edit(field, value);
}

async function browse(field: Tool): Promise<void> {
  if (choosingPath || closing) {
    return;
  }
  choosingPath = true;
  refreshUpdateState();
  settingsDialog.setAttribute("closedby", "none");
  try {
    const path = await invoke<string | null>("choose_tool", { field });
    if (path !== null) {
      input(field).value = path;
      edit(field);
    }
  } catch (error) {
    fieldError(field, errorMessage(error));
  } finally {
    settingsDialog.removeAttribute("closedby");
    choosingPath = false;
    refreshUpdateState();
  }
}

function enableFields(enabled: boolean): void {
  for (const section of sections) {
    section.disabled = !enabled;
  }
}

export async function dismissSettings(): Promise<void> {
  if (!settingsDialog.open || closing || choosingPath) {
    return;
  }
  const confirmation = document.querySelector<HTMLDialogElement>("dialog.gui-confirm[open]");
  if (confirmation) {
    confirmation.close();
    return;
  }
  closing = true;
  refreshUpdateState();
  // Another Escape during the flush may issue a non-cancelable close request.
  settingsDialog.setAttribute("closedby", "none");
  const focused = document.activeElement;
  const oldFailures = failureCount;
  enableFields(false);
  try {
    // The nested dialog may already be closed while its close event is still queued.
    await deletion;
    await saves.flush();
    if (oldFailures === failureCount) {
      session++;
      gpuRevision++;
      checks.clear();
      for (const field of keyFields) {
        input(field).value = "";
      }
      settingsDialog.close();
      return;
    }
  } catch (error) {
    showStatus(errorMessage(error));
  } finally {
    settingsDialog.removeAttribute("closedby");
  }
  closing = false;
  refreshUpdateState();
  enableFields(loaded);
  if (loaded) {
    void checkGpu();
  }
  if (focused instanceof HTMLElement) {
    focused.focus();
  }
}

function reportDeletion(message: string, failed = false): void {
  deletionStatus.textContent = message;
  deletionStatus.hidden = !message;
  deletionStatus.classList.toggle("settings-error", failed);
}

async function deleteSavedWork(): Promise<void> {
  if (closing || choosingPath) {
    return;
  }
  deleteAutosaves.disabled = true;
  try {
    const { videoId, videoName } = await invoke<AutosaveDeletionPlan>("plan_autosave_deletion");
    if (closing) {
      return;
    }
    // The modal blocks clicks. Leave its opener focusable so the browser can
    // restore focus immediately on Escape, before the queued close event.
    deleteAutosaves.disabled = false;
    deleteAutosaves.focus();
    const keep = videoName ? `開いている「${videoName}」の作業内容は残ります。` : "";
    const confirmed = await confirmDialog({
      title: videoName
        ? "他の動画の作業内容をすべて削除しますか？"
        : "すべての動画の作業内容を削除しますか？",
      message:
        keep +
        "動画ファイルや書き出したテキストは削除されません。削除した作業内容は復元できません。",
      confirmLabel: "一括削除",
      danger: true,
    });
    if (!confirmed) {
      return;
    }
    deleteAutosaves.disabled = true;
    reportDeletion("保存した作業内容を削除しています…");
    const { deleted, failed } = await invoke<AutosaveDeletion>("delete_autosaves", { videoId });
    if (failed) {
      reportDeletion(
        `作業内容を ${deleted} 件削除しました。${failed} 件は削除できませんでした。`,
        true,
      );
    } else {
      reportDeletion(
        deleted ? `作業内容を ${deleted} 件削除しました。` : "削除対象の作業内容はありません。",
      );
    }
  } catch (error) {
    reportDeletion(`作業内容を削除できませんでした · ${errorMessage(error)}`, true);
  } finally {
    deleteAutosaves.disabled = false;
    if (document.activeElement === document.body) {
      deleteAutosaves.focus();
    }
  }
}

async function loadSettings(current: number): Promise<void> {
  const settings = await invoke<SettingsView>("read_settings");
  if (current !== session || closing) {
    return;
  }
  input("ffmpegPath").value = settings.ffmpegPath ?? "";
  input("ffprobePath").value = settings.ffprobePath ?? "";
  input("analysisBase").value = settings.analysisBase ?? "";
  input("analysisModel").value = settings.analysisModel ?? "";
  for (const field of keyFields) {
    setKeyPlaceholder(field, settings[`${field}Set`]);
  }
  for (const field of fields) {
    fieldError(field, settings.errors[field] ?? "");
  }
  for (const field of keyFields) {
    resetCheck(field);
  }
  loaded = true;
  enableFields(true);
  savedGpu = settings.gpuAssist;
  void checkGpu();
}

// Let the shared gear open the modal once, then restore this session's fields.
openSettings.addEventListener(
  "click",
  (event) => {
    if (settingsDialog.open || openSettings.disabled || editor.inert) {
      event.stopImmediatePropagation();
    }
  },
  true,
);
openSettings.addEventListener("click", () => {
  const current = ++session;
  closing = false;
  loaded = false;
  enableFields(false);
  showStatus("");
  reportDeletion("");
  saveErrors.clear();
  for (const field of fields) {
    fieldError(field, "");
    if (field !== "gpuAssist") {
      input(field).value = "";
    }
  }
  for (const field of keyFields) {
    setKeyPlaceholder(field, false);
  }
  for (const field of checkFields) {
    resetCheck(field);
  }
  setGpuAvailable(false);
  settingsDialog.scrollTop = 0;
  void loadSettings(current).catch((error: unknown) => {
    if (current === session) {
      showStatus(errorMessage(error));
    }
  });
});

settingsDialog.addEventListener("cancel", (event) => {
  event.preventDefault();
  void dismissSettings();
});
// Intercept the shared button before its immediate close so pending saves can fail visibly.
settingsDialog.querySelector<HTMLButtonElement>(".gui-close")!.addEventListener(
  "click",
  (event) => {
    event.stopImmediatePropagation();
    void dismissSettings();
  },
  true,
);
for (const field of checkFields) {
  element(`check-${ids[field]}`, HTMLButtonElement).addEventListener(
    "click",
    () => void check(field),
  );
}

for (const field of keyFields) {
  const key = input(field);
  // A placeholder has no characters for the browser to delete, so no input event fires.
  key.addEventListener("keydown", (event) => {
    if (
      !composing(event) &&
      !event.repeat &&
      maskedKeys.has(field) &&
      !key.value &&
      (event.key === "Backspace" || event.key === "Delete")
    ) {
      event.preventDefault();
      edit(field, "");
    }
  });
}

for (const field of fields) {
  if (field === "gpuAssist") {
    continue;
  }
  const control = input(field);
  const changed = () => {
    // Cancelling IME composition can leave a masked field empty without a deletion.
    if (maskedKeys.has(field) && !control.value) {
      return;
    }
    maskedKeys.delete(field);
    edit(field);
  };
  control.addEventListener("input", (event) => {
    if (!(event instanceof InputEvent && event.isComposing)) {
      changed();
    }
  });
  control.addEventListener("compositionend", changed);
}
gpu.addEventListener("change", () => edit("gpuAssist", String(gpu.checked)));
element("browse-ffmpeg", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("ffmpegPath"),
);
element("browse-ffprobe", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("ffprobePath"),
);
deleteAutosaves.addEventListener("click", () => {
  if (deletion) return;
  deletion = deleteSavedWork().finally(() => {
    deletion = undefined;
    refreshUpdateState();
  });
  refreshUpdateState();
});
