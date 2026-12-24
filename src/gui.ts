import { getVersion } from "@tauri-apps/api/app";

import { element } from "./lib/dom.js";
import { mountGui } from "./lib/tauri-gui.js";

const version = await getVersion().catch(() => "");
export const gui = mountGui({
  main: element("editor", HTMLElement),
  header: element("workspace-bar", HTMLElement),
  settings: element("settings", HTMLElement),
  version,
});
export const openSettings = gui.settingsButton!;
export const settingsDialog = gui.settingsDialog!;
settingsDialog.querySelector<HTMLElement>(".gui-version")!.hidden = !version;
window.addEventListener("pagehide", (event) => {
  if (!event.persisted) gui.dispose();
});

// Only the action button invokes onConfirm. The queued close event covers all dismissals.
export function confirmDialog(
  options: Omit<Parameters<typeof gui.confirm>[0], "onConfirm">,
): Promise<boolean> {
  return new Promise((resolve) => {
    const dialog = gui.confirm({ ...options, onConfirm: () => resolve(true) });
    dialog.addEventListener("close", () => resolve(false), { once: true });
  });
}
