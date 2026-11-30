export interface Marker {
  id: string;
  start: number;
  seen: number | null;
  heading: string;
  reviewed: boolean;
}

export interface Session {
  version: 1;
  game: string;
  position: number;
  markers: Marker[];
}

interface ReviewState {
  markers: Marker[];
  selectedId: string | null;
}

export class Review {
  private state: ReviewState = { markers: [], selectedId: null };
  private saved = this.state.markers;
  private undoStack: ReviewState[] = [];
  private redoStack: ReviewState[] = [];

  onlyUnreviewed = false;

  get markers(): Marker[] {
    return this.state.markers;
  }

  get selected(): Marker | undefined {
    return this.visible.find((marker) => marker.id === this.state.selectedId);
  }

  get visible(): Marker[] {
    return this.ordered.filter((marker) => !this.onlyUnreviewed || !marker.reviewed);
  }

  get ordered(): Marker[] {
    return [...this.markers].sort((left, right) => left.start - right.start);
  }

  get dirty(): boolean {
    return this.state.markers !== this.saved;
  }

  get canUndo(): boolean {
    return this.undoStack.length > 0;
  }

  get canRedo(): boolean {
    return this.redoStack.length > 0;
  }

  reset(markers: Marker[]): void {
    this.state = { markers, selectedId: null };
    this.saved = markers;
    this.undoStack = [];
    this.redoStack = [];
    this.onlyUnreviewed = false;
  }

  markSaved(): void {
    this.saved = this.state.markers;
  }

  select(marker: Marker): void {
    this.state = { ...this.state, selectedId: marker.id };
  }

  add(marker: Marker): void {
    this.replace([...this.markers, marker], marker.id);
  }

  update(marker: Marker): void {
    const original = this.markers.find((row) => row.id === marker.id);
    if (
      !original ||
      (original.start === marker.start &&
        original.heading === marker.heading &&
        original.reviewed === marker.reviewed)
    ) {
      return;
    }
    this.replace(
      this.markers.map((row) => (row.id === marker.id ? marker : row)),
      marker.id,
    );
  }

  remove(marker: Marker): void {
    this.replace(
      this.markers.filter((row) => row.id !== marker.id),
      this.state.selectedId === marker.id ? null : this.state.selectedId,
    );
  }

  nearest(position: number, direction: number): Marker | undefined {
    const visible = this.visible;
    return direction > 0
      ? visible.find((marker) => marker.start > position)
      : visible.reverse().find((marker) => marker.start < position);
  }

  undo(): void {
    const previous = this.undoStack.pop();
    if (previous) {
      this.redoStack.push(this.state);
      this.state = previous;
    }
  }

  redo(): void {
    const next = this.redoStack.pop();
    if (next) {
      this.undoStack.push(this.state);
      this.state = next;
    }
  }

  private replace(markers: Marker[], selectedId: string | null): void {
    this.undoStack.push(this.state);
    if (this.undoStack.length > 100) {
      this.undoStack.shift();
    }
    this.redoStack = [];
    this.state = { markers, selectedId };
  }
}

function wholeMilliseconds(seconds: number): number {
  const scaled = seconds * 1000;
  // Correct floating-point error on exact decimal milliseconds while
  // preserving the original whole second used by the description renderer.
  return Math.min(Math.floor(seconds) * 1000 + 999, Math.floor(scaled + scaled * Number.EPSILON));
}

export function quantizeTime(seconds: number): number {
  return wholeMilliseconds(seconds) / 1000;
}

export function formatTime(seconds: number, precise = true): string {
  const milliseconds = wholeMilliseconds(seconds);
  const hours = Math.floor(milliseconds / 3_600_000);
  const minutes = Math.floor(milliseconds / 60_000) % 60;
  const remainder = Math.floor(milliseconds / 1_000) % 60;
  const clock = [hours, minutes, remainder]
    .map((number) => String(number).padStart(2, "0"))
    .join(":");
  return precise ? clock + "." + String(milliseconds % 1000).padStart(3, "0") : clock;
}

export function parseTime(text: string): number | undefined {
  const parts = text.trim().split(":");
  const seconds = parts.pop();
  if (!seconds || parts.length > 2 || !/^\d+(\.\d{1,3})?$/u.test(seconds)) {
    return undefined;
  }
  if (parts.length > 0 && Number(seconds) >= 60) {
    return undefined;
  }
  let minutes = 0;
  for (const [index, part] of parts.entries()) {
    if (!/^\d+$/u.test(part) || (index > 0 && Number(part) >= 60)) {
      return undefined;
    }
    minutes = minutes * 60 + Number(part);
  }
  const result = minutes * 60 + Number(seconds);
  return Number.isSafeInteger(Math.round(result * 1000)) ? result : undefined;
}

export type Shortcut =
  | { action: "seek" | "step" | "marker"; direction: -1 | 1 }
  | { action: "play" | "add" | "caption" | "remove" | "undo" | "redo" };

export function composing(event: KeyboardEvent): boolean {
  // WebKit uses 229 for some keys completing a composition.
  return event.isComposing || event.keyCode === 229;
}

export function shortcut(event: KeyboardEvent, editing: boolean): Shortcut | undefined {
  if (editing || composing(event)) {
    return undefined;
  }
  const arrow = event.key === "ArrowLeft" || event.key === "ArrowRight";
  if (arrow && !event.metaKey && !event.ctrlKey && !(event.altKey && event.shiftKey)) {
    const direction = event.key === "ArrowLeft" ? -1 : 1;
    const action = event.altKey ? "marker" : event.shiftKey ? "step" : "seek";
    return { action, direction };
  }
  if (event.key.toLowerCase() === "z" && event.ctrlKey !== event.metaKey && !event.altKey) {
    return { action: event.shiftKey ? "redo" : "undo" };
  }
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) {
    return undefined;
  }
  switch (event.key.toLowerCase()) {
    case " ":
      return { action: "play" };
    case "m":
      return { action: "add" };
    case "e":
      return { action: "caption" };
    case "delete":
    case "backspace":
      return { action: "remove" };
    default:
      return undefined;
  }
}
