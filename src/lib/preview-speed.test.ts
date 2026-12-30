// @vitest-environment jsdom

import { describe, expect, it, vi } from "vitest";

import { mountPreviewSpeed } from "./preview-speed.js";

function fixture() {
  const video = document.createElement("video");
  const select = document.createElement("select");
  const speed = mountPreviewSpeed(video, select);
  const choose = (rate: string) => {
    select.value = rate;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  };
  return { video, select, speed, choose };
}

describe("preview speed", () => {
  it("initializes the exact ordered choices at 1.0×, disabled before loading", () => {
    const { select, video, choose } = fixture();
    expect([...select.options].map((option) => option.text)).toEqual([
      "0.25×",
      "0.5×",
      "0.75×",
      "1.0×",
      "1.25×",
      "1.5×",
      "1.75×",
      "2.0×",
      "3.0×",
      "4.0×",
    ]);
    expect(select.disabled).toBe(true);
    expect(select.value).toBe("1");
    choose("4");
    expect(select.value).toBe("1");
    expect(video.playbackRate).toBe(1);
  });

  it("applies every choice immediately without seeking, pausing, playing or changing volume", () => {
    const { select, speed, video, choose } = fixture();
    const pause = vi.spyOn(video, "pause");
    const play = vi.spyOn(video, "play");
    video.currentTime = 12;
    video.volume = 0.6;
    speed.setDisabled(false);
    for (const option of select.options) {
      choose(option.value);
      expect(video.playbackRate).toBe(Number(option.value));
      expect(video.defaultPlaybackRate).toBe(Number(option.value));
      expect(video.currentTime).toBe(12);
      expect(video.volume).toBe(0.6);
    }
    expect(pause).not.toHaveBeenCalled();
    expect(play).not.toHaveBeenCalled();
    choose("invalid");
    expect(select.value).toBe("4");
    expect(video.playbackRate).toBe(4);
  });

  it("steps through adjacent rates with focused arrow keys, without propagating shortcuts", () => {
    const { select, speed, video, choose } = fixture();
    const wrapper = document.createElement("div");
    wrapper.append(select);
    const caught = vi.fn();
    wrapper.addEventListener("keydown", caught);
    const press = (key: string) =>
      select.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
    speed.setDisabled(false);
    choose("1.5");
    expect(press("ArrowDown")).toBe(false);
    expect(video.playbackRate).toBe(1.75);
    expect(press("ArrowUp")).toBe(false);
    expect(video.playbackRate).toBe(1.5);
    choose("4");
    press("ArrowDown");
    expect(video.playbackRate).toBe(4);
    expect(caught).not.toHaveBeenCalled();
    speed.setDisabled(true);
    press("ArrowUp");
    expect(video.playbackRate).toBe(4);
  });

  it("retains the session rate across media resets, but resets on a new mount", () => {
    const { video, select, speed, choose } = fixture();
    speed.setDisabled(false);
    choose("1.75");
    video.playbackRate = 1;
    speed.apply();
    expect(video.playbackRate).toBe(1.75);
    expect(video.defaultPlaybackRate).toBe(1.75);
    expect(select.value).toBe("1.75");
    expect(fixture().video.playbackRate).toBe(1);
  });
});
