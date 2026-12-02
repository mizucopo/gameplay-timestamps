import { afterEach, expect, it, vi } from "vitest";

import { SettingsSaves } from "./settings-saves.js";

afterEach(() => vi.useRealTimers());

it("debounces typing and saves each field's latest value", async () => {
  vi.useFakeTimers();
  const save = vi.fn(async (_field: string, _value: string) => {});
  const saves = new SettingsSaves(save);

  saves.edit("url", "http://");
  saves.edit("model", "vision");
  await vi.advanceTimersByTimeAsync(300);
  saves.edit("url", "http://localhost:8000/v1");
  await vi.advanceTimersByTimeAsync(300);
  expect(save).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(50);
  expect(save.mock.calls).toEqual([
    ["url", "http://localhost:8000/v1"],
    ["model", "vision"],
  ]);
});

it("flushes fresh edits after an active write without storing a superseded value", async () => {
  vi.useFakeTimers();
  let finish: () => void = () => {};
  const blocking = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const save = vi.fn(async (field: string, _value: string) => {
    if (field === "url") {
      await blocking;
    }
  });
  const saves = new SettingsSaves(save);

  saves.edit("url", "http://localhost:8000/v1");
  saves.edit("model", "old");
  const first = saves.flush();
  saves.edit("model", "current");
  const closing = saves.flush();
  expect(save.mock.calls).toEqual([["url", "http://localhost:8000/v1"]]);
  finish();
  await Promise.all([first, closing]);
  expect(save.mock.calls).toEqual([
    ["url", "http://localhost:8000/v1"],
    ["model", "current"],
  ]);
});
