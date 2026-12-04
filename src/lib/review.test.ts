import { describe, expect, it } from "vitest";

import { formatTime, parseTime, quantizeTime, Review, shortcut } from "./review.js";
import type { Marker } from "./review.js";

const detected: Marker = { id: "detected", start: 2, seen: 5, heading: "依頼", reviewed: false };
const manual: Marker = { id: "manual", start: 5.25, seen: null, heading: "港へ", reviewed: false };

describe("marker review", () => {
  it("preserves evidence and restores the selected marker across undo and redo", () => {
    const review = new Review();
    review.reset([detected]);
    review.select(detected);
    const edited = { ...detected, start: 3.5, heading: "依頼を受ける" };
    review.update(edited);
    review.remove(edited);
    review.add(manual);
    expect(review.markers).toEqual([manual]);
    review.undo();
    expect(review.markers).toEqual([]);
    review.undo();
    expect(review.selected).toEqual(edited);
    expect(review.selected?.seen).toBe(5);
    review.undo();
    expect(review.selected).toEqual(detected);
    expect(review.canUndo).toBe(false);
    review.redo();
    expect(review.selected).toEqual(edited);
  });

  it("replaces imported markers in a single undoable edit", () => {
    const review = new Review();
    const original = { ...detected, reviewed: true };
    review.reset([original]);
    review.select(original);

    review.replaceAll([manual]);
    expect(review.markers).toEqual([manual]);
    expect(review.selected).toBeUndefined();
    review.undo();
    expect(review.selected).toEqual(original);
    expect(review.canUndo).toBe(false);
    review.redo();
    expect(review.markers).toEqual([manual]);
  });

  it("navigates visible rows strictly before or after the current source time", () => {
    const review = new Review();
    review.reset([manual, { ...detected, reviewed: true }]);
    expect(review.nearest(manual.start, -1)?.id).toBe(detected.id);
    expect(review.nearest(0, -1)).toBeUndefined();
    review.onlyUnreviewed = true;
    expect(review.nearest(manual.start, -1)).toBeUndefined();
    expect(review.nearest(manual.start, 1)).toBeUndefined();
    expect(review.nearest(detected.start, 1)).toEqual(manual);
    expect(review.ordered).toHaveLength(2);
  });

  it("supports fractional and long recording clocks and rejects malformed times", () => {
    expect(parseTime("7:10:47.250")).toBe(25_847.25);
    expect(formatTime(25_847.25)).toBe("07:10:47.250");
    expect(parseTime("2:03.5")).toBe(123.5);
    expect(parseTime("120.05")).toBe(120.05);
    for (const invalid of ["", ".", "60:60:00", "-1", "1:60", "0.1000", "99999999999999999:00"]) {
      expect(parseTime(invalid)).toBeUndefined();
    }
  });
});

describe("editor shortcuts", () => {
  function key(name: string, overrides: Partial<KeyboardEvent> = {}): KeyboardEvent {
    return {
      key: name,
      altKey: false,
      metaKey: false,
      ctrlKey: false,
      shiftKey: false,
      ...overrides,
    } as KeyboardEvent;
  }

  it("distinguishes transport, nearest marker, and frame shortcuts", () => {
    expect(shortcut(key("ArrowLeft"), false)).toEqual({ action: "seek", direction: -1 });
    expect(shortcut(key("ArrowRight", { shiftKey: true }), false)).toEqual({
      action: "step",
      direction: 1,
    });
    expect(shortcut(key("ArrowLeft", { altKey: true }), false)).toEqual({
      action: "marker",
      direction: -1,
    });
    expect(shortcut(key("z", { metaKey: true }), false)).toEqual({ action: "undo" });
    expect(shortcut(key("Z", { ctrlKey: true, shiftKey: true }), false)).toEqual({
      action: "redo",
    });
    expect(shortcut(key("Backspace"), false)).toEqual({ action: "remove" });
    expect(shortcut(key("Delete"), false)).toEqual({ action: "remove" });
    expect(shortcut(key("m"), false)).toEqual({ action: "add" });
    expect(shortcut(key("e"), false)).toEqual({ action: "caption" });
  });

  it("leaves editing and IME keys to the input", () => {
    for (const name of ["m", "e", "Delete", "Backspace", "ArrowLeft", " "]) {
      expect(shortcut(key(name), true)).toBeUndefined();
    }
    expect(shortcut(key("m", { isComposing: true }), false)).toBeUndefined();
    expect(shortcut(key("Backspace", { keyCode: 229 }), false)).toBeUndefined();
  });
});

it("keeps display, edits and export on the same side of a second boundary", () => {
  expect(formatTime(5.9996)).toBe("00:00:05.999");
  const captured = quantizeTime(5.9996);
  expect(parseTime(formatTime(captured))).toBe(captured);
  expect(Math.floor(captured)).toBe(5);
  expect(formatTime(1.001)).toBe("00:00:01.001");
});
