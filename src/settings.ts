import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";

import { confirmDialog } from "./lib/confirm.js";
import { element, errorMessage } from "./lib/dom.js";
import { composing } from "./lib/review.js";
import { SettingsSaves } from "./lib/settings-saves.js";
import { createHelp, mountGui } from "./lib/tauri-gui.js";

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
const version = await getVersion().catch(() => "");
const gui = mountGui({
  main: editor,
  header: element("workspace-bar", HTMLElement),
  settings: settingsPanel,
  version,
});
export const openSettings = gui.settingsButton!;
export const settingsDialog = gui.settingsDialog!;
settingsPanel.hidden = false;
settingsDialog.id = "settings-dialog";
openSettings.id = "open-settings";
openSettings.title = "設定";
openSettings.setAttribute("aria-haspopup", "dialog");
openSettings.setAttribute("aria-controls", settingsDialog.id);
settingsDialog.querySelector<HTMLElement>(".gui-version")!.hidden = !version;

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
const deleteDialog = element("confirm-delete-autosaves", HTMLDialogElement);
const deletionStatus = element("autosave-deletion-status", HTMLElement);
const gpu = input("gpuAssist");
const gpuStatus = element("gpu-assist-status", HTMLElement);
const videoEdits = new Set<Field>();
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

async function checkGpu(): Promise<void> {
  gpu.checked = savedGpu ?? false;
  gpuStatus.classList.remove("available");
  if (savedGpu === false) {
    gpuStatus.textContent = "手動オフ · CPU を使用";
    return;
  }
  const revision = ++gpuRevision;
  gpuStatus.textContent = savedGpu ? "手動オン · 利用可否を確認中…" : "利用可否を確認中…";
  const { available, reason } = await invoke<{ available: boolean; reason: string }>(
    "check_gpu_assist",
  ).catch((error: unknown) => ({ available: false, reason: errorMessage(error) }));
  if (revision !== gpuRevision) {
    return;
  }
  gpu.checked = savedGpu ?? available;
  const mode = savedGpu ? "手動オン" : available ? "初期オン" : "初期オフ";
  gpuStatus.classList.toggle("available", available);
  gpuStatus.textContent = `${available ? "利用可能" : "利用不可"} · ${mode} · ${reason}`;
}

const saves = new SettingsSaves<Field>(async (field, value) => {
  try {
    await invoke("update_setting", { field, value });
    if (field === "gpuAssist") {
      savedGpu = value === "" ? null : value === "true";
    }
    if (keyFields.some((key) => key === field)) {
      setKeyPlaceholder(field, Boolean(value.trim()));
    }
  } catch (error) {
    if (!saves.isPending(field)) {
      failureCount += 1;
      saveErrors.add(field);
      fieldError(field, errorMessage(error));
    }
  } finally {
    // Check the saved combination only once, even when both tool paths changed together.
    if (!saves.isPending(field) && videoEdits.delete(field) && !videoEdits.size && !closing) {
      void checkGpu();
    }
  }
});

function resetCheck(field: CheckField): void {
  checks.delete(field);
  element(`check-${ids[field]}`, HTMLButtonElement).disabled = false;
  element(`${ids[field]}-result`, HTMLElement).hidden = true;
}

async function check(field: CheckField): Promise<void> {
  const button = element(`check-${ids[field]}`, HTMLButtonElement);
  const result = element(`${ids[field]}-result`, HTMLElement);
  const token = Symbol();
  checks.set(field, token);
  button.disabled = true;
  result.classList.remove("settings-error");
  result.textContent = "確認中…";
  result.hidden = false;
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
      result.textContent = message;
    }
  } catch (error) {
    if (checks.get(field) === token) {
      result.classList.add("settings-error");
      result.textContent = errorMessage(error);
    }
  } finally {
    if (checks.get(field) === token) {
      checks.delete(field);
      button.disabled = false;
    }
  }
}

function edit(field: Field, value = input(field).value): void {
  if (field === "analysisBase") {
    resetCheck("analysisKey");
  } else if (field !== "analysisModel" && field !== "gpuAssist") {
    resetCheck(field);
  }
  saveErrors.delete(field);
  fieldError(field, "");
  if (field === "gpuAssist" || field === "ffmpegPath" || field === "ffprobePath") {
    gpuRevision += 1;
    videoEdits.add(field);
    gpuStatus.classList.remove("available");
    gpuStatus.textContent = "設定を保存中…";
    if (!videoEdits.has("gpuAssist")) {
      gpu.checked = savedGpu ?? false;
    }
  }
  saves.edit(field, value);
}

async function browse(field: Tool): Promise<void> {
  if (choosingPath || closing) {
    return;
  }
  choosingPath = true;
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
  }
}

function enableFields(enabled: boolean): void {
  for (const section of sections) {
    section.disabled = !enabled;
  }
}

export async function dismissSettings(): Promise<void> {
  if (deleteDialog.open) {
    deleteDialog.close();
    return;
  }
  if (!settingsDialog.open || closing || choosingPath) {
    return;
  }
  closing = true;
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
    element("delete-autosaves-heading", HTMLElement).textContent = videoName
      ? "他の動画の作業内容をすべて削除しますか？"
      : "すべての動画の作業内容を削除しますか？";
    const keep = element("keep-autosave", HTMLElement);
    keep.textContent = videoName ? `開いている「${videoName}」の作業内容は残ります。` : "";
    keep.hidden = !videoName;
    if (!(await confirmDialog(deleteDialog))) {
      return;
    }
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
  gpu.checked = false;
  gpuStatus.textContent = "";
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
element("reset-gpu-assist", HTMLButtonElement).addEventListener("click", () => {
  gpu.checked = false;
  edit("gpuAssist", "");
});
element("browse-ffmpeg", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("ffmpegPath"),
);
element("browse-ffprobe", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("ffprobePath"),
);
deleteAutosaves.addEventListener("click", () => {
  deletion = deleteSavedWork();
});
