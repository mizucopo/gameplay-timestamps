const rates = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2, 3, 4] as const;

/** Keep preview speed independent of the source video and exported timestamps. */
export function mountPreviewSpeed(video: HTMLVideoElement, select: HTMLSelectElement) {
  let rate: (typeof rates)[number] = 1;
  for (const value of rates) {
    const label = Number.isInteger(value) ? value.toFixed(1) : String(value);
    const option = document.createElement("option");
    option.textContent = label + "×";
    option.value = String(value);
    select.append(option);
  }

  function apply(): void {
    video.defaultPlaybackRate = rate;
    video.playbackRate = rate;
    select.value = String(rate);
  }

  select.addEventListener("change", () => {
    const next = rates.find((value) => String(value) === select.value);
    if (select.disabled || next === undefined) {
      select.value = String(rate);
      return;
    }
    rate = next;
    apply();
  });

  // Native select controls can open their platform popup via mouse or keyboard.
  // A focused, closed selector also supports direct stepping on WebViews whose
  // default arrow handling does not change the selection until the popup opens.
  select.addEventListener("keydown", (event) => {
    if (
      select.disabled ||
      event.altKey ||
      event.ctrlKey ||
      event.metaKey ||
      event.shiftKey ||
      (event.key !== "ArrowDown" && event.key !== "ArrowUp") ||
      (globalThis.CSS?.supports?.("selector(:open)") && select.matches(":open"))
    ) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    const next = rates[rates.indexOf(rate) + (event.key === "ArrowDown" ? 1 : -1)];
    if (next !== undefined) {
      rate = next;
      apply();
    }
  });

  function setDisabled(disabled: boolean): void {
    select.disabled = disabled;
  }

  setDisabled(true);
  apply();
  return { apply, setDisabled };
}
