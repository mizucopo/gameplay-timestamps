import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

import { confirmDialog } from "./lib/confirm.js";
import { element, errorMessage } from "./lib/dom.js";
import { SettingsSaves } from "./lib/settings-saves.js";

const ids = {
  ffmpegPath: "ffmpeg-path",
  ffprobePath: "ffprobe-path",
  analysisBase: "analysis-base",
  analysisModel: "analysis-model",
  analysisKey: "analysis-key",
  geminiKey: "gemini-key",
  braveKey: "brave-key",
  tavilyKey: "tavily-key",
  searchCommand: "search-command",
} as const;

type Field = keyof typeof ids;
type Tool = "ffmpegPath" | "ffprobePath" | "searchCommand";
const keyFields = ["analysisKey", "geminiKey", "braveKey", "tavilyKey"] as const;

interface SettingsView {
  ffmpegPath: string | null;
  ffprobePath: string | null;
  analysisBase: string | null;
  analysisModel: string | null;
  analysisKeySet: boolean;
  geminiKeySet: boolean;
  braveKeySet: boolean;
  tavilyKeySet: boolean;
  searchCommand: string | null;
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

const sections = document.querySelectorAll<HTMLFieldSetElement>(".settings-section");
const status = element("settings-status", HTMLElement);
const deleteAutosaves = element("delete-autosaves", HTMLButtonElement);
const deleteDialog = element("confirm-delete-autosaves", HTMLDialogElement);
const deletionStatus = element("autosave-deletion-status", HTMLElement);
const fields = Object.keys(ids) as Field[];
let loaded = false;
let choosingPath = false;
let closing = false;
let deleting = false;
let failureCount = 0;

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
  input(field).placeholder = configured ? "••••••••" : "未設定";
}

const saves = new SettingsSaves<Field>(async (field, value) => {
  try {
    await invoke("update_setting", { field, value });
    if (keyFields.some((key) => key === field)) {
      setKeyPlaceholder(field, Boolean(value.trim()));
    }
  } catch (error) {
    if (!saves.isPending(field)) {
      failureCount += 1;
      fieldError(field, errorMessage(error));
    }
  }
});

function edit(field: Field): void {
  fieldError(field, "");
  saves.edit(field, input(field).value);
}

async function browse(field: Tool): Promise<void> {
  if (choosingPath || closing) {
    return;
  }
  choosingPath = true;
  try {
    const path = await invoke<string | null>("choose_tool", { field });
    if (path !== null) {
      input(field).value = path;
      edit(field);
    }
  } catch (error) {
    fieldError(field, errorMessage(error));
  } finally {
    choosingPath = false;
  }
}

function enableFields(enabled: boolean): void {
  for (const section of sections) {
    section.disabled = !enabled;
  }
}

async function dismiss(): Promise<void> {
  if (closing || choosingPath || deleting) {
    return;
  }
  closing = true;
  const focused = document.activeElement;
  const oldFailures = failureCount;
  enableFields(false);
  try {
    await saves.flush();
    if (oldFailures === failureCount) {
      await invoke("close_settings");
      return;
    }
  } catch (error) {
    showStatus(errorMessage(error));
  }
  closing = false;
  enableFields(loaded);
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
  if (closing || deleting || choosingPath) {
    return;
  }
  deleting = true;
  deleteAutosaves.disabled = true;
  try {
    const { videoId, videoName } = await invoke<AutosaveDeletionPlan>("plan_autosave_deletion");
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
    deleting = false;
    deleteAutosaves.disabled = false;
    deleteAutosaves.focus();
  }
}

async function showVersion(): Promise<void> {
  const version = await getVersion().catch(() => null);
  if (version) {
    const label = element("settings-version", HTMLElement);
    label.textContent = `バージョン ${version}`;
    label.hidden = false;
  }
}

async function initialize(): Promise<void> {
  const window = getCurrentWindow();
  await window.onCloseRequested((event) => {
    event.preventDefault();
    void dismiss();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !event.isComposing && !deleteDialog.open) {
      event.preventDefault();
      void dismiss();
    }
  });
  const settings = await invoke<SettingsView>("read_settings");
  input("ffmpegPath").value = settings.ffmpegPath ?? "";
  input("ffprobePath").value = settings.ffprobePath ?? "";
  input("analysisBase").value = settings.analysisBase ?? "";
  input("analysisModel").value = settings.analysisModel ?? "";
  input("searchCommand").value = settings.searchCommand ?? "";
  for (const field of keyFields) {
    setKeyPlaceholder(field, settings[`${field}Set`]);
  }
  for (const [field, message] of Object.entries(settings.errors)) {
    fieldError(field as Field, message);
  }
  if (!closing) {
    loaded = true;
    enableFields(true);
    input("ffmpegPath").focus();
  }
}

for (const field of fields) {
  input(field).addEventListener("input", (event) => {
    if (!(event instanceof InputEvent && event.isComposing)) {
      edit(field);
    }
  });
  input(field).addEventListener("compositionend", () => edit(field));
}
element("browse-ffmpeg", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("ffmpegPath"),
);
element("browse-ffprobe", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("ffprobePath"),
);
element("browse-search-command", HTMLButtonElement).addEventListener(
  "click",
  () => void browse("searchCommand"),
);
for (const field of [...keyFields, "searchCommand"] as const) {
  element(`clear-${ids[field]}`, HTMLButtonElement).addEventListener("click", () => {
    input(field).value = "";
    edit(field);
  });
}
deleteAutosaves.addEventListener("click", () => void deleteSavedWork());
void showVersion();
void initialize().catch((error: unknown) => showStatus(errorMessage(error)));
