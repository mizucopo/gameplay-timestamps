import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

import { confirmDialog, gui } from "./gui.js";
import {
  dismissSettings,
  openSettings,
  settingsDialog,
  settingsAreBusy,
  setSettingsUpdaterRefresh,
} from "./settings.js";
import { startUpdater } from "./lib/updater.js";
import { VideoAutosave } from "./lib/autosave.js";
import { createPreviewVolume } from "./lib/tauri-gui.js";
import { element, errorMessage } from "./lib/dom.js";
import { composing, formatTime, parseTime, quantizeTime, Review, shortcut } from "./lib/review.js";
import type { Marker, Session } from "./lib/review.js";
import { ThumbnailPanel } from "./lib/thumbnails.js";

interface VideoInfo {
  id: number;
  path: string;
  duration: number;
  preview_url?: string;
}

interface OpenedVideo extends VideoInfo {
  session: Session | null;
  autosave_error: string | null;
}

interface Analysis {
  markers: Pick<Marker, "start" | "seen" | "heading">[];
  output: string;
  extraction: string;
}

type GameLookup =
  { status: "no_matches" } | { status: "refine" } | { status: "choices"; candidates: string[] };

const video = element("video", HTMLVideoElement);
const game = element("game", HTMLInputElement);
const lookupGame = element("lookup-game", HTMLButtonElement);
const gameWarning = element("game-warning", HTMLElement);
const gameChoice = element("game-choice", HTMLDialogElement);
const gameCandidates = element("game-candidates", HTMLElement);
const analyze = element("analyze", HTMLButtonElement);
const openVideo = element("open-video", HTMLButtonElement);
const workspace = element("editor", HTMLElement);
const status = element("status", HTMLElement);
const autosaveError = element("autosave-error", HTMLElement);
const play = element("play", HTMLButtonElement);
const backward = element("step-back", HTMLButtonElement);
const forward = element("step-forward", HTMLButtonElement);
const speedDown = element("speed-down", HTMLButtonElement);
const speedValue = element("speed-value", HTMLOutputElement);
const speedUp = element("speed-up", HTMLButtonElement);
const volume = createPreviewVolume(video);
element("transport", HTMLElement).append(volume.element);
window.addEventListener("pagehide", (event) => {
  if (!event.persisted) volume.dispose();
});
const clock = element("clock", HTMLTimeElement);
const add = element("add", HTMLButtonElement);
const markers = element("markers", HTMLOListElement);
const pins = element("pins", HTMLElement);
const unreviewed = element("unreviewed", HTMLInputElement);
const undo = element("undo", HTMLButtonElement);
const redo = element("redo", HTMLButtonElement);
const selection = element("selected", HTMLElement);
const start = element("start", HTMLInputElement);
const heading = element("heading", HTMLInputElement);
const reviewed = element("reviewed", HTMLInputElement);
const goStart = element("go-start", HTMLButtonElement);
const goSeen = element("go-seen", HTMLButtonElement);
const remove = element("remove", HTMLButtonElement);
const copy = element("copy", HTMLButtonElement);
const loadText = element("load-text", HTMLButtonElement);
const saveText = element("save-text", HTMLButtonElement);
const tracks = element("tracks", HTMLElement);
const waveform = element("waveform", HTMLCanvasElement);
const waveformStatus = element("waveform-status", HTMLElement);
const playhead = element("playhead", HTMLElement);
const menu = element("marker-menu", HTMLElement);

const review = new Review();
const playbackRates = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;
let source: VideoInfo | null = null;
let sourceVersion = 0;
let playbackRevision = 0;
let playbackRate: (typeof playbackRates)[number] = 1;
let frameStepPending = false;
let busy = false;
let suspending = false;
let broadGameQuery: string | null = null;
let pendingPosition = 0;
let refreshingClock = false;
let menuAnchor: HTMLElement | null = null;
const composingInputs = new Set<EventTarget>();
// Keep a typed game name and the active recording safe across pending autosaves.
const refreshUpdater = startUpdater(
  () =>
    source !== null ||
    game.value !== "" ||
    busy ||
    suspending ||
    gameChoice.open ||
    settingsAreBusy() ||
    !!document.querySelector(".gui-confirm[open], .gui-notice[open]"),
  gui.version ? { gui } : {},
);
setSettingsUpdaterRefresh(refreshUpdater);
// Dialog close does not bubble; let the closing dialog restore focus first.
document.addEventListener("close", () => queueMicrotask(refreshUpdater), true);
const saves = new VideoAutosave(
  () => ({
    version: 1,
    game: game.value,
    position: quantizeTime(position()),
    markers: review.markers,
  }),
  (videoId, session) => invoke("save_autosave", { videoId, session }),
  (message) => {
    const text = message ?? "";
    if (text !== autosaveError.textContent) {
      autosaveError.textContent = text;
      autosaveError.title = text;
      autosaveError.hidden = message === null;
    }
  },
);
const thumbnails = new ThumbnailPanel({
  begin: () => {
    if (busy) {
      return false;
    }
    begin("");
    return true;
  },
  end,
  currentFrame: () => {
    video.pause();
    return position();
  },
  jump: (time) => {
    video.pause();
    seek(time);
  },
  hints: () =>
    review.ordered.map((marker) => ({ time: marker.seen ?? marker.start, label: marker.heading })),
});

function notice(message: string, error = false): void {
  status.textContent = message;
  status.classList.toggle("error", error);
  status.title = message;
}

function duration(): number {
  if (!source) {
    return 0;
  }
  return Number.isFinite(video.duration) && video.duration > 0
    ? Math.min(source.duration, video.duration)
    : source.duration;
}

function constrain(time: number): number {
  return Math.max(0, Math.min(duration(), time));
}

function position(): number {
  return video.readyState > 0 ? constrain(video.currentTime) : pendingPosition;
}

function seek(target: number): void {
  playbackRevision++;
  pendingPosition = constrain(target);
  if (video.readyState > 0) {
    video.currentTime = pendingPosition;
  }
  renderClock();
  scheduleAutosave();
}

function renderClock(): void {
  const time = position();
  clock.textContent = formatTime(time);
  if (source && duration() > 0) {
    playhead.style.left = `${(time / duration()) * 100}%`;
  }
}

function followPlayback(): void {
  renderClock();
  if (video.paused || video.ended) {
    refreshingClock = false;
  } else {
    requestAnimationFrame(followPlayback);
  }
}

function transportState(): void {
  const loaded = source !== null && !video.error;
  play.disabled = !loaded;
  backward.disabled = !loaded || !video.paused || frameStepPending;
  forward.disabled = backward.disabled;
  speedDown.disabled = !loaded || playbackRate === playbackRates[0];
  speedUp.disabled = !loaded || playbackRate === playbackRates.at(-1);
  volume.setDisabled(!loaded);
  const playing = !video.paused;
  play.toggleAttribute("data-playing", playing);
  play.setAttribute("aria-label", playing ? "一時停止" : "再生");
  if (playing && !refreshingClock) {
    refreshingClock = true;
    requestAnimationFrame(followPlayback);
  }
}

function controlState(): void {
  openVideo.disabled = busy;
  game.disabled = busy;
  const query = game.value.trim();
  const refineGame = query === broadGameQuery;
  lookupGame.disabled = busy || !query;
  analyze.disabled = busy || source === null || !query;
  gameWarning.hidden = !refineGame;
  if (refineGame) {
    game.setAttribute("aria-describedby", gameWarning.id);
  } else {
    game.removeAttribute("aria-describedby");
  }
  add.disabled = busy || source === null;
  undo.disabled = busy || !review.canUndo;
  redo.disabled = busy || !review.canRedo;
  unreviewed.disabled = busy || review.markers.length === 0;
  selection.inert = busy;
  markers.inert = busy;
  pins.inert = busy;
  copy.disabled = busy || review.markers.length === 0;
  loadText.disabled = busy || source === null;
  saveText.disabled = copy.disabled;
  thumbnails.update(source !== null, busy);
  transportState();
}

function begin(message: string, blockSettings = false): void {
  busy = true;
  refreshUpdater();
  openSettings.disabled = blockSettings;
  notice(message);
  controlState();
}

function end(): void {
  busy = false;
  refreshUpdater();
  openSettings.disabled = false;
  controlState();
}

function scheduleAutosave(): void {
  if (source && !suspending) {
    saves.schedule();
  }
}

async function saveOrConfirmDiscard(): Promise<boolean> {
  return (
    (await saves.flush()) ||
    confirmDialog({
      title: "自動保存できていない編集があります",
      message: "このまま続けると、現在の編集内容が失われます。",
      confirmLabel: "破棄して続ける",
      danger: true,
    })
  );
}

function pauseEditor(): boolean {
  const wasPlaying = !video.paused;
  suspending = true;
  refreshUpdater();
  workspace.inert = true;
  closeMenu();
  video.pause();
  playbackRevision++;
  return wasPlaying;
}

function resumeEditor(wasPlaying: boolean): void {
  suspending = false;
  refreshUpdater();
  workspace.inert = false;
  if (wasPlaying) {
    void video.play().catch((error: unknown) => notice(errorMessage(error), true));
  }
}

function applySpeed(): void {
  video.defaultPlaybackRate = playbackRate;
  video.playbackRate = playbackRate;
  speedValue.value = playbackRate.toFixed(2);
}

function stepSpeed(direction: -1 | 1): void {
  const next = playbackRates[playbackRates.indexOf(playbackRate) + direction];
  if (next === undefined) {
    return;
  }
  playbackRate = next;
  applySpeed();
  transportState();
}

function loadVideo({ session, autosave_error: loadError, ...next }: OpenedVideo): void {
  game.value = session?.game ?? (source ? "" : game.value);
  broadGameQuery = null;
  sourceVersion++;
  playbackRevision++;
  source = next;
  thumbnails.reset();
  pendingPosition = Math.max(0, Math.min(next.duration, session?.position ?? 0));
  review.reset(session?.markers ?? []);
  unreviewed.checked = false;
  frameStepPending = false;
  element("video-name", HTMLElement).textContent = next.path.split(/[/\\]/u).pop() ?? next.path;
  element("video-name", HTMLElement).title = next.path;
  element("preview-empty", HTMLElement).hidden = true;
  playhead.hidden = false;
  video.src = next.preview_url ?? convertFileSrc(next.path);
  video.load();
  saves.open(
    next.id,
    {
      version: 1,
      game: session?.game ?? "",
      position: quantizeTime(pendingPosition),
      markers: review.markers,
    },
    loadError,
  );
  applySpeed();
  renderMarkers();
  renderClock();
  populateTimeline(sourceVersion);
}

async function chooseVideo(): Promise<void> {
  if (busy || suspending) {
    return;
  }
  const resumePlayback = pauseEditor();
  let changedVideo = false;
  begin("動画を開いています…");
  try {
    if (!(await saveOrConfirmDiscard())) {
      notice("");
      return;
    }
    const chosen = await invoke<OpenedVideo | null>("choose_video");
    if (chosen) {
      loadVideo(chosen);
      changedVideo = true;
    }
    notice(chosen?.session ? "自動保存した作業を復元しました" : "");
  } catch (error) {
    notice(errorMessage(error), true);
  } finally {
    resumeEditor(!changedVideo && resumePlayback);
    end();
    scheduleAutosave();
  }
}

async function importDescription(): Promise<void> {
  if (busy || !source) {
    return;
  }
  begin("", true);
  try {
    const rows = await invoke<Pick<Marker, "start" | "heading">[] | null>("choose_description", {
      duration: duration(),
    });
    if (!rows) return;
    if (
      review.markers.length > 0 &&
      !(await confirmDialog({
        title: "既存マーカーを置き換えますか？",
        message: "読み込んだテキストの一覧に置き換えます。",
        confirmLabel: "置き換える",
      }))
    ) {
      return;
    }
    review.replaceAll(rows.map((row) => ({ ...row, id: markerId(), seen: null, reviewed: false })));
    review.onlyUnreviewed = false;
    unreviewed.checked = false;
    renderMarkers();
    notice(`テキストを読み込みました · ${rows.length} 件`);
    void saves.flush();
  } catch (error) {
    notice(errorMessage(error), true);
  } finally {
    end();
  }
}

async function findGame(): Promise<void> {
  const query = game.value.trim();
  if (!query || busy || gameChoice.open) {
    return;
  }
  begin("ゲーム名の候補を探しています…", true);
  let result: GameLookup;
  try {
    result = await invoke<GameLookup>("lookup_game", { query });
  } catch (error) {
    notice(`ゲーム名の候補を取得できません · ${errorMessage(error)}`, true);
    return;
  } finally {
    end();
  }

  broadGameQuery = result.status === "refine" ? query : null;
  controlState();
  if (result.status === "no_matches") {
    notice("候補が見つかりませんでした。入力したゲーム名で解析するか、入力を修正できます。");
    game.focus();
    return;
  }

  notice("");
  if (result.status === "refine") {
    game.focus();
    return;
  }

  gameCandidates.replaceChildren(
    ...result.candidates.map((name) => {
      const option = document.createElement("button");
      option.type = "button";
      option.className = "gui-button";
      option.textContent = name;
      option.addEventListener("click", () => {
        game.value = name;
        scheduleAutosave();
        controlState();
        gameChoice.close();
      });
      return option;
    }),
  );
  gameChoice.showModal();
}

async function analyzeVideo(): Promise<void> {
  const title = game.value.trim();
  if (!source || !title || busy) {
    return;
  }
  broadGameQuery = null;
  begin("", true);
  try {
    if (!(await saveOrConfirmDiscard())) {
      return;
    }
    openSettings.disabled = false;
    notice("解析中…");
    const result = await invoke<Analysis>("analyze_video", { game: title });
    review.reset(
      result.markers.map((marker) => ({
        ...marker,
        start: constrain(marker.start),
        seen: marker.seen === null ? null : constrain(marker.seen),
        id: markerId(),
        reviewed: false,
      })),
    );
    unreviewed.checked = false;
    notice(`解析完了 · ${result.markers.length} 件 · ${result.extraction}`);
    status.title = `${result.extraction}\n${result.output}`;
    renderMarkers();
    scheduleAutosave();
  } catch (error) {
    notice(`解析失敗 · ${errorMessage(error)}`, true);
  } finally {
    end();
  }
}

async function exportDescription(command: "copy_description" | "save_description"): Promise<void> {
  if (busy || review.markers.length === 0) {
    return;
  }
  const rows = review.ordered.map((marker) => ({ start: marker.start, heading: marker.heading }));
  begin("概要欄を出力しています…");
  try {
    const result = await invoke<unknown>(command, { rows });
    if (command === "copy_description") {
      notice("概要欄をコピーしました");
    } else {
      notice(result === true ? "概要欄を保存しました" : "");
    }
  } catch (error) {
    notice(errorMessage(error), true);
  } finally {
    end();
  }
}

function togglePlayback(): void {
  if (!source || video.error) {
    return;
  }
  playbackRevision++;
  if (video.paused) {
    if (video.ended) {
      seek(0);
    }
    void video.play().catch((error: unknown) => notice(errorMessage(error), true));
  } else {
    video.pause();
  }
}

async function stepFrame(direction: number): Promise<void> {
  if (!source || video.readyState === 0 || !video.paused || frameStepPending) {
    return;
  }
  const revision = playbackRevision;
  const version = sourceVersion;
  frameStepPending = true;
  transportState();
  try {
    const target = await invoke<number>("step_frame", { position: position(), direction });
    if (version === sourceVersion && revision === playbackRevision && video.paused) {
      seek(target);
    }
  } catch (error) {
    if (version === sourceVersion) {
      notice(errorMessage(error), true);
    }
  } finally {
    if (version === sourceVersion) {
      frameStepPending = false;
      transportState();
    }
  }
}

function selectMarker(
  marker: Marker,
  {
    focusRow = false,
    preservePlayback = false,
  }: { focusRow?: boolean; preservePlayback?: boolean } = {},
): void {
  review.select(marker);
  if (!preservePlayback) {
    video.pause();
  }
  seek(marker.start);
  renderMarkers(focusRow);
}

function addMarker(): void {
  if (busy || !source) {
    return;
  }
  review.add({
    id: markerId(),
    start: quantizeTime(position()),
    seen: null,
    heading: "場面の記録",
    reviewed: false,
  });
  scheduleAutosave();
  renderMarkers();
}

function removeMarker(marker?: Marker): void {
  if (busy || !marker) {
    return;
  }
  review.remove(marker);
  scheduleAutosave();
  renderMarkers();
}

function changeHistory(direction: "undo" | "redo"): void {
  if (busy) {
    return;
  }
  review[direction]();
  scheduleAutosave();
  renderMarkers();
}

function markerId(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

function markerLabel(marker: Marker): string {
  return `${formatTime(marker.start)} ${marker.heading}（${marker.seen === null ? "手動" : "自動"}）`;
}

function span(text: string, className: string): HTMLSpanElement {
  const label = document.createElement("span");
  label.className = className;
  label.textContent = text;
  return label;
}

function button(
  text: string,
  className: string,
  action: (event: MouseEvent) => void,
): HTMLButtonElement {
  const control = document.createElement("button");
  control.type = "button";
  control.textContent = text;
  control.className = className;
  control.addEventListener("click", action);
  return control;
}

function closeMenu(returnFocus = false): void {
  if (returnFocus) {
    menuAnchor?.focus();
  }
  menu.hidden = true;
  menuAnchor = null;
}

function openMenu(anchor: HTMLElement, x: number, y: number, items: HTMLButtonElement[]): void {
  menu.replaceChildren(...items);
  for (const item of items) {
    item.setAttribute("role", "menuitem");
  }
  menuAnchor = anchor;
  menu.hidden = false;
  menu.style.left = `${Math.max(4, Math.min(x, innerWidth - menu.offsetWidth - 4))}px`;
  menu.style.top = `${Math.max(4, Math.min(y, innerHeight - menu.offsetHeight - 4))}px`;
  items[0]?.focus();
}

function rowMenu(marker: Marker, anchor: HTMLElement, x: number, y: number): void {
  openMenu(anchor, x, y, [
    button("除外（Delete／⌫）", "secondary-danger", () => {
      closeMenu();
      review.select(marker);
      removeMarker(marker);
    }),
  ]);
}

function renderMarkers(focusRow = false): void {
  const selected = review.selected;
  const visible = review.visible;
  let selectedButton: HTMLButtonElement | undefined;
  const rows = visible.map((marker) => {
    const row = document.createElement("li");
    const main = button("", "marker-row", () =>
      selectMarker(marker, { focusRow: true, preservePlayback: true }),
    );
    main.setAttribute("aria-pressed", String(selected?.id === marker.id));
    main.title = markerLabel(marker);
    const origin = marker.seen === null ? "manual" : "automatic";
    main.append(
      span(formatTime(marker.start), "row-time"),
      span(marker.heading, "row-heading"),
      span(marker.reviewed ? "✓" : "", "row-reviewed"),
      span(marker.seen === null ? "手動" : "自動", `origin ${origin}`),
    );
    if (marker.reviewed) {
      main.setAttribute("aria-label", `${markerLabel(marker)}、確認済み`);
    }
    const more = button("⋯", "more", () => {
      const box = more.getBoundingClientRect();
      rowMenu(marker, more, box.left, box.bottom);
    });
    more.setAttribute("aria-label", `${marker.heading}の操作`);
    more.setAttribute("aria-haspopup", "menu");
    row.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      rowMenu(marker, main, event.clientX, event.clientY);
    });
    row.append(main, more);
    if (selected?.id === marker.id) {
      selectedButton = main;
    }
    return row;
  });
  markers.replaceChildren(...rows);
  const empty = element("marks-empty", HTMLElement);
  empty.hidden = rows.length > 0;
  empty.textContent =
    review.onlyUnreviewed && review.markers.length > 0
      ? "未確認のタイムスタンプはありません"
      : "タイムスタンプはありません";

  selection.hidden = selected === undefined;
  element("selection-empty", HTMLElement).hidden = selected !== undefined;
  if (selected) {
    start.value = formatTime(selected.start);
    heading.value = selected.heading;
    reviewed.checked = selected.reviewed;
  }
  goSeen.hidden = !selected || selected.seen === null || selected.seen === selected.start;
  goSeen.title = selected?.seen == null ? "" : `判定の根拠 ${formatTime(selected.seen)}`;
  renderPins(visible, selected?.id);
  controlState();
  selectedButton?.scrollIntoView({ block: "nearest" });
  if (focusRow) {
    selectedButton?.focus({ preventScroll: true });
  }
}

function renderPins(visible: Marker[], selectedId?: string): void {
  const total = duration();
  if (total <= 0) {
    pins.replaceChildren();
    return;
  }

  // Nearby flags share a menu so two markers at the same time stay selectable.
  const spacing = (total * 28) / Math.max(1, pins.clientWidth);
  const groups: { first: Marker; items: Marker[] }[] = [];
  for (const marker of visible) {
    const group = groups.at(-1);
    if (group && marker.start - group.first.start < spacing) {
      group.items.push(marker);
    } else {
      groups.push({ first: marker, items: [marker] });
    }
  }
  const controls = groups.map(({ first, items }) => {
    const cluster = items.length > 1;
    const origin = first.seen === null ? "manual" : "automatic";
    const control = button(
      cluster ? String(items.length) : "",
      `pin ${cluster ? "cluster" : origin}`,
      () => {
        if (!cluster) {
          selectMarker(first);
          return;
        }
        const box = control.getBoundingClientRect();
        openMenu(
          control,
          box.left,
          box.bottom,
          items.map((marker) =>
            button(markerLabel(marker), "", () => {
              closeMenu();
              selectMarker(marker);
            }),
          ),
        );
      },
    );
    const label = cluster ? `${items.length} 件のタイムスタンプ` : markerLabel(first);
    control.title = label;
    control.setAttribute("aria-label", label);
    control.setAttribute("aria-pressed", String(items.some((item) => item.id === selectedId)));
    control.style.left = `${(first.start / total) * 100}%`;
    return control;
  });
  pins.replaceChildren(...controls);
}

function renderRuler(): void {
  const ruler = element("ruler", HTMLElement);
  const total = duration();
  if (total <= 0) {
    ruler.replaceChildren();
    return;
  }
  const divisions = Math.max(2, Math.floor(ruler.clientWidth / 110));
  const labels = Array.from({ length: divisions + 1 }, (_, index) =>
    span(formatTime((total * index) / divisions, false), "ruler-label"),
  );
  ruler.replaceChildren(...labels);
}

function showWaveform(values: number[]): void {
  const context = waveform.getContext("2d");
  if (!context) {
    return;
  }
  const height = waveform.height;
  context.clearRect(0, 0, waveform.width, height);
  context.strokeStyle = getComputedStyle(waveform).getPropertyValue("--gui-success").trim();
  context.beginPath();
  for (const [index, peak] of values.entries()) {
    const x = ((index + 0.5) * waveform.width) / values.length;
    const amplitude = Math.max(0.4, Math.min(1, peak) * (height / 2 - 2));
    context.moveTo(x, height / 2 - amplitude);
    context.lineTo(x, height / 2 + amplitude);
  }
  context.stroke();
}

function showThumbnails(images: (string | null)[]): void {
  const children = images.map((value) => {
    const frame = document.createElement("div");
    if (value) {
      const image = new Image();
      image.alt = "";
      image.src = value;
      frame.append(image);
    }
    return frame;
  });
  element("frames", HTMLElement).replaceChildren(...children);
}

function populateTimeline(version: number): void {
  showThumbnails(Array<string | null>(12).fill(null));
  showWaveform([]);
  waveformStatus.textContent = "波形を作成中…";
  renderRuler();
  void invoke<(string | null)[]>("timeline_thumbnails")
    .then((images) => {
      if (version === sourceVersion) {
        showThumbnails(images);
      }
    })
    .catch((error: unknown) => {
      if (version === sourceVersion) {
        const frames = element("frames", HTMLElement);
        frames.textContent = "サムネイルを作成できませんでした";
        frames.title = errorMessage(error);
      }
    });
  void invoke<number[]>("timeline_waveform")
    .then((values) => {
      if (version === sourceVersion) {
        showWaveform(values);
        waveformStatus.textContent = values.length > 0 ? "" : "音声トラックなし";
      }
    })
    .catch((error: unknown) => {
      if (version === sourceVersion) {
        waveformStatus.textContent = "波形を作成できませんでした";
        waveformStatus.title = errorMessage(error);
      }
    });
}

function editField(event: KeyboardEvent, field: HTMLInputElement): void {
  if (
    (event.key !== "Enter" && event.key !== "Escape") ||
    (event.key === "Escape" && event.repeat) ||
    composing(event) ||
    composingInputs.has(field)
  ) {
    return;
  }
  const marker = review.selected;
  if (busy || !marker) {
    return;
  }
  event.preventDefault();
  event.stopPropagation();
  if (event.key === "Enter") {
    if (field === start) {
      const time = parseTime(field.value);
      if (time === undefined || time > duration()) {
        notice("動画内の時刻を入力してください（時:分:秒.ミリ秒）", true);
        return;
      }
      review.update({ ...marker, start: time });
      video.pause();
      seek(time);
    } else {
      const caption = field.value.trim();
      if (!caption || /[\r\n\u0085\u2028\u2029]/u.test(caption)) {
        notice("空欄や改行を含むラベルは使えません", true);
        return;
      }
      review.update({ ...marker, heading: caption });
    }
    notice("");
    scheduleAutosave();
  }
  field.blur();
  renderMarkers();
}

function handleShortcut(event: KeyboardEvent): void {
  if (suspending || event.defaultPrevented || document.querySelector("dialog[open]")) {
    return;
  }
  if (!menu.hidden) {
    if (event.key === "Escape") {
      event.preventDefault();
      closeMenu(true);
    }
    return;
  }
  const target = event.target;
  if (target instanceof Element && target.closest("#thumbnail-panel, .sidebar-views")) {
    return;
  }
  const editing =
    target instanceof HTMLElement &&
    (target.isContentEditable ||
      target.matches("input[type=text], input:not([type]), textarea, select"));
  const action = shortcut(event, editing || (target !== null && composingInputs.has(target)));
  if (!source || !action) {
    return;
  }
  if (
    action.action === "play" &&
    (target === speedDown ||
      target === speedUp ||
      target === lookupGame ||
      (target instanceof HTMLInputElement && target.type === "checkbox"))
  ) {
    return;
  }
  if (busy && !["play", "seek", "step"].includes(action.action)) {
    return;
  }
  event.preventDefault();
  switch (action.action) {
    case "seek":
      seek(position() + action.direction * 5);
      break;
    case "step":
      void stepFrame(action.direction);
      break;
    case "marker": {
      const next = review.nearest(position(), action.direction);
      if (next) {
        selectMarker(next);
      }
      break;
    }
    case "play":
      togglePlayback();
      break;
    case "add":
      if (!event.repeat) {
        addMarker();
      }
      break;
    case "caption":
      if (review.selected) {
        heading.focus();
        heading.select();
      }
      break;
    case "remove":
      if (!event.repeat) {
        removeMarker(review.selected);
      }
      break;
    case "undo":
    case "redo":
      changeHistory(action.action);
      break;
  }
}

openVideo.addEventListener("click", () => void chooseVideo());
// Moving focus to the gear must not cancel a pending marker edit.
openSettings.addEventListener("mousedown", (event) => {
  if (document.activeElement === start || document.activeElement === heading) {
    event.preventDefault();
  }
});
openSettings.addEventListener("click", () => {
  closeMenu();
  video.pause();
  playbackRevision++;
  refreshUpdater();
});
settingsDialog.addEventListener("close", () => {
  if (document.activeElement !== start && document.activeElement !== heading) {
    openSettings.focus();
  }
  refreshUpdater();
});
element("analyze-form", HTMLFormElement).addEventListener("submit", (event) => {
  event.preventDefault();
  void analyzeVideo();
});
game.addEventListener("input", (event) => {
  refreshUpdater();
  controlState();
  if (!composingInputs.has(game) && !(event instanceof InputEvent && event.isComposing)) {
    scheduleAutosave();
  }
});
game.addEventListener("compositionend", scheduleAutosave);
lookupGame.addEventListener("click", () => void findGame());
gameChoice.addEventListener("close", () => game.focus());
copy.addEventListener("click", () => void exportDescription("copy_description"));
loadText.addEventListener("click", () => void importDescription());
saveText.addEventListener("click", () => void exportDescription("save_description"));

video.addEventListener("loadedmetadata", () => {
  seek(pendingPosition);
  applySpeed();
  renderRuler();
  renderPins(review.visible, review.selected?.id);
  transportState();
});
video.addEventListener("error", () => {
  notice(
    "動画を再生できません。保存先に接続できるか、ファイルが破損していないか、この端末で再生できる形式かを確認してください。",
    true,
  );
  transportState();
});
for (const name of ["play", "pause", "ended", "timeupdate", "seeked"]) {
  video.addEventListener(name, () => {
    renderClock();
    transportState();
  });
}
video.addEventListener("pause", scheduleAutosave);
video.addEventListener("ended", scheduleAutosave);
setInterval(() => {
  if (source && !suspending && !video.paused) {
    void saves.flush();
  }
}, 5000);
play.addEventListener("click", togglePlayback);
backward.addEventListener("click", () => void stepFrame(-1));
forward.addEventListener("click", () => void stepFrame(1));
speedDown.addEventListener("click", () => stepSpeed(-1));
speedUp.addEventListener("click", () => stepSpeed(1));
tracks.addEventListener("click", (event) => {
  if (!source || (event.target instanceof Element && event.target.closest("button"))) {
    return;
  }
  const box = tracks.getBoundingClientRect();
  seek(((event.clientX - box.left) * duration()) / box.width);
});
new ResizeObserver(() => {
  renderRuler();
  renderPins(review.visible, review.selected?.id);
}).observe(tracks);

add.addEventListener("click", addMarker);
remove.addEventListener("click", () => removeMarker(review.selected));
goStart.addEventListener("click", () => {
  if (review.selected) {
    video.pause();
    seek(review.selected.start);
  }
});
goSeen.addEventListener("click", () => {
  const seen = review.selected?.seen;
  if (seen != null) {
    video.pause();
    seek(seen);
  }
});
reviewed.addEventListener("change", () => {
  if (review.selected) {
    review.update({ ...review.selected, reviewed: reviewed.checked });
    scheduleAutosave();
    renderMarkers();
  }
});
unreviewed.addEventListener("change", () => {
  review.onlyUnreviewed = unreviewed.checked;
  renderMarkers();
});
undo.addEventListener("click", () => changeHistory("undo"));
redo.addEventListener("click", () => changeHistory("redo"));
for (const input of [start, heading]) {
  input.addEventListener("keydown", (event) => editField(event, input));
  input.addEventListener("blur", (event) => {
    if (settingsDialog.open || event.relatedTarget === openSettings) {
      return;
    }
    const marker = review.selected;
    input.value = marker ? (input === start ? formatTime(marker.start) : marker.heading) : "";
  });
}

document.addEventListener("compositionstart", (event) => {
  if (event.target) {
    composingInputs.add(event.target);
  }
});
document.addEventListener("compositionend", (event) => {
  const target = event.target;
  if (target) {
    setTimeout(() => composingInputs.delete(target), 0);
  }
});
document.addEventListener("pointerdown", (event) => {
  if (!menu.hidden && event.target instanceof Node && !menu.contains(event.target)) {
    closeMenu();
  }
});
document.addEventListener("keydown", handleShortcut);
void getCurrentWindow()
  .onCloseRequested(async (event) => {
    if (settingsDialog.open) {
      event.preventDefault();
      await dismissSettings();
      return;
    }
    if (busy || suspending || gameChoice.open) {
      event.preventDefault();
      return;
    }
    const resumePlayback = pauseEditor();
    if (!(await saveOrConfirmDiscard())) {
      event.preventDefault();
      resumeEditor(resumePlayback);
    }
  })
  .catch((error: unknown) => notice(errorMessage(error), true));
renderMarkers();
