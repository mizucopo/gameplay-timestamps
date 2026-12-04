import { afterEach, expect, test, vi } from "vitest";

import { VideoAutosave } from "./autosave.js";
import type { Session } from "./review.js";

afterEach(() => vi.useRealTimers());

test("coalesces edits and only writes a changed session", async () => {
  vi.useFakeTimers();
  let current: Session = { version: 1, game: "", position: 0, markers: [] };
  const write = vi.fn().mockResolvedValue(undefined);
  const saves = new VideoAutosave(() => current, write, vi.fn());
  saves.open(1, current, null);

  current = { ...current, game: "ゲーム" };
  saves.schedule();
  await vi.advanceTimersByTimeAsync(250);
  current = { ...current, position: 1.25 };
  saves.schedule();
  await vi.advanceTimersByTimeAsync(250);
  expect(write).not.toHaveBeenCalled();
  await vi.runAllTimersAsync();
  expect(write).toHaveBeenCalledExactlyOnceWith(1, current);
  await expect(saves.flush()).resolves.toBe(true);
  expect(write).toHaveBeenCalledTimes(1);
});

test("flush waits for a running save, then saves the latest position before switching", async () => {
  vi.useFakeTimers();
  let current: Session = { version: 1, game: "", position: 0, markers: [] };
  const write = vi
    .fn()
    .mockImplementationOnce(() => new Promise<void>((resolve) => setTimeout(resolve, 100)))
    .mockResolvedValue(undefined);
  const saves = new VideoAutosave(() => current, write, vi.fn());
  saves.open(1, current, null);

  current = { ...current, position: 3 };
  const initial = saves.flush();
  current = { ...current, position: 4 };
  const final = saves.flush();
  expect(write).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(100);
  await Promise.all([initial, final]);
  expect(write).toHaveBeenNthCalledWith(2, 1, current);

  current = { ...current, position: 0, markers: [] };
  saves.open(2, current, null);
  await saves.flush();
  expect(write).toHaveBeenCalledTimes(2);
});

test("reports unsaved changes and retries the snapshot after a write failure", async () => {
  let current: Session = { version: 1, game: "", position: 0, markers: [] };
  const write = vi
    .fn()
    .mockRejectedValueOnce(new Error("書き込み失敗"))
    .mockResolvedValue(undefined);
  const showError = vi.fn();
  const saves = new VideoAutosave(() => current, write, showError);
  saves.open(1, current, null);
  current = { ...current, game: "編集したゲーム名" };

  await expect(saves.flush()).resolves.toBe(false);
  expect(showError).toHaveBeenLastCalledWith("未保存 · 書き込み失敗");
  await expect(saves.flush()).resolves.toBe(true);
  expect(write).toHaveBeenNthCalledWith(2, 1, current);
  expect(showError).toHaveBeenLastCalledWith(null);
});

test("returns to the saved status if a failed edit is undone", async () => {
  const baseline: Session = { version: 1, game: "", position: 0, markers: [] };
  let current = baseline;
  const write = vi.fn().mockRejectedValue(new Error("書き込み失敗"));
  const showError = vi.fn();
  const saves = new VideoAutosave(() => current, write, showError);
  saves.open(1, baseline, null);

  current = { ...baseline, game: "変更" };
  await expect(saves.flush()).resolves.toBe(false);
  current = baseline;
  await expect(saves.flush()).resolves.toBe(true);
  expect(write).toHaveBeenCalledTimes(1);
  expect(showError).toHaveBeenLastCalledWith(null);
});
