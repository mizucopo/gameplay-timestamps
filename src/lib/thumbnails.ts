import { invoke } from "@tauri-apps/api/core";

import { element, errorMessage } from "./dom.js";
import { formatTime } from "./review.js";

interface Preview {
  id: number;
  time: number;
  summary: string;
  image: string;
}

interface ThumbnailEditor {
  begin: () => boolean;
  end: () => void;
  currentFrame: () => number;
  jump: (time: number) => void;
  hints: () => { time: number; label: string }[];
}

export class ThumbnailPanel {
  private readonly markersTab = element("show-markers", HTMLButtonElement);
  private readonly thumbnailsTab = element("show-thumbnails", HTMLButtonElement);
  private readonly markers = element("timestamps-panel", HTMLElement);
  private readonly panel = element("thumbnail-panel", HTMLElement);
  private readonly settings = element("thumbnail-settings", HTMLDetailsElement);
  private readonly key = element("thumbnail-key", HTMLInputElement);
  private readonly keyApply = element("thumbnail-key-apply", HTMLButtonElement);
  private readonly recommend = element("recommend-thumbnail", HTMLButtonElement);
  private readonly manual = element("manual-thumbnail", HTMLButtonElement);
  private readonly status = element("thumbnail-status", HTMLElement);
  private readonly exhaustionNotice = element("thumbnail-exhausted", HTMLElement);
  private readonly drafts = element("thumbnail-drafts", HTMLElement);
  private readonly image = element("thumbnail-preview", HTMLImageElement);
  private readonly index = element("thumbnail-index", HTMLOutputElement);
  private readonly summary = element("thumbnail-summary", HTMLElement);
  private readonly source = element("thumbnail-source", HTMLButtonElement);
  private readonly previous = element("previous-thumbnail", HTMLButtonElement);
  private readonly next = element("next-thumbnail", HTMLButtonElement);
  private readonly png = element("save-thumbnail-png", HTMLButtonElement);
  private readonly jpeg = element("save-thumbnail-jpeg", HTMLButtonElement);

  private previews: Preview[] = [];
  private selected = 0;

  constructor(private readonly editor: ThumbnailEditor) {
    this.markersTab.addEventListener("click", () => this.show(false));
    this.thumbnailsTab.addEventListener("click", () => this.show(true));
    element("thumbnail-key-form", HTMLFormElement).addEventListener("submit", (event) => {
      event.preventDefault();
      void this.configure();
    });
    this.recommend.addEventListener("click", () => void this.generate(false));
    this.manual.addEventListener("click", () => void this.generate(true));
    this.previous.addEventListener("click", () => this.select(this.selected - 1));
    this.next.addEventListener("click", () => this.select(this.selected + 1));
    this.source.addEventListener("click", () => {
      const preview = this.previews[this.selected];
      if (preview) {
        this.editor.jump(preview.time);
      }
    });
    this.png.addEventListener("click", () => void this.save("png"));
    this.jpeg.addEventListener("click", () => void this.save("jpeg"));
  }

  reset(): void {
    this.previews = [];
    this.selected = 0;
    this.exhaustionNotice.hidden = true;
    this.image.removeAttribute("src");
    this.drafts.hidden = true;
    this.notice("");
  }

  update(loaded: boolean, busy: boolean): void {
    this.key.disabled = busy;
    this.keyApply.disabled = busy;
    this.recommend.disabled = !loaded || busy || !this.exhaustionNotice.hidden;
    this.recommend.textContent = this.previews.length ? "別の場面で作り直す" : "おすすめから作成";
    this.manual.disabled = !loaded || busy;
    this.png.disabled = busy;
    this.jpeg.disabled = busy;
  }

  private show(thumbnails: boolean): void {
    this.panel.hidden = !thumbnails;
    this.markers.hidden = thumbnails;
    this.markersTab.setAttribute("aria-pressed", String(!thumbnails));
    this.thumbnailsTab.setAttribute("aria-pressed", String(thumbnails));
  }

  private notice(text: string, error = false): void {
    this.status.hidden = !text;
    this.status.textContent = text;
    this.status.classList.toggle("error", error);
  }

  private select(index: number): void {
    const preview = this.previews[index];
    if (preview) {
      this.selected = index;
      this.image.src = preview.image;
      this.index.value = `${index + 1} / ${this.previews.length}`;
      this.source.textContent = `元動画の ${formatTime(preview.time)} へ`;
      this.summary.textContent = preview.summary;
      this.previous.disabled = index === 0;
      this.next.disabled = index + 1 === this.previews.length;
      this.drafts.hidden = false;
    }
  }

  private async configure(): Promise<void> {
    if (!this.editor.begin()) {
      return;
    }
    const key = this.key.value;
    this.key.value = "";
    try {
      await invoke("configure_thumbnail", { key });
      this.settings.open = false;
      this.settings.querySelector("summary")?.focus();
      this.notice("Gemini API キーを設定しました");
    } catch (error) {
      this.notice(errorMessage(error), true);
    } finally {
      this.editor.end();
    }
  }

  private async generate(manual: boolean): Promise<void> {
    if (!this.editor.begin()) {
      return;
    }
    try {
      const source = manual
        ? { mode: "manual", position: this.editor.currentFrame() }
        : { mode: "recommended" };
      this.notice(
        manual ? "現在位置から画像を生成しています…" : "見どころから画像を生成しています…",
      );
      const preview = await invoke<Preview | null>("generate_thumbnail", {
        source,
        hints: this.editor.hints(),
      });
      if (preview) {
        this.previews.push(preview);
        this.select(this.previews.length - 1);
        this.notice("サムネイルを生成しました");
      } else {
        this.exhaustionNotice.hidden = false;
        this.notice("");
      }
    } catch (error) {
      this.notice(errorMessage(error), true);
    } finally {
      this.editor.end();
    }
  }

  private async save(format: "png" | "jpeg"): Promise<void> {
    const preview = this.previews[this.selected];
    if (!preview || !this.editor.begin()) {
      return;
    }
    try {
      if (await invoke<boolean>("save_thumbnail", { id: preview.id, format })) {
        this.notice("サムネイルを保存しました");
      }
    } catch (error) {
      this.notice(errorMessage(error), true);
    } finally {
      this.editor.end();
    }
  }
}
