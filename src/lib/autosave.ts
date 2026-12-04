import { errorMessage } from "./dom.js";
import type { Session } from "./review.js";

interface RecordingSave {
  id: number;
  saved: Session;
  restorationError: string | null;
}

export class VideoAutosave {
  private recording?: RecordingSave;
  private timer?: ReturnType<typeof setTimeout>;
  private active: Promise<boolean> | undefined;

  constructor(
    private readonly snapshot: () => Session,
    private readonly write: (id: number, session: Session) => Promise<void>,
    private readonly reportError: (message: string | null) => void,
  ) {}

  open(id: number, saved: Session, loadError: string | null): void {
    clearTimeout(this.timer);
    const restorationError = loadError && `自動保存データを復元できません · ${loadError}`;
    this.recording = { id, saved, restorationError };
    this.reportError(restorationError);
  }

  schedule(): void {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.flush(), 500);
  }

  async flush(): Promise<boolean> {
    clearTimeout(this.timer);
    while (this.active) {
      await this.active;
    }
    const recording = this.recording;
    if (!recording) {
      return true;
    }
    const session = this.snapshot();
    const { saved } = recording;
    if (
      saved.game === session.game &&
      saved.position === session.position &&
      saved.markers === session.markers
    ) {
      this.reportError(recording.restorationError);
      return true;
    }
    this.active = this.save(recording, session).finally(() => {
      this.active = undefined;
    });
    return this.active;
  }

  private async save(recording: RecordingSave, session: Session): Promise<boolean> {
    try {
      await this.write(recording.id, session);
      recording.saved = session;
      recording.restorationError = null;
      this.reportError(null);
      return true;
    } catch (error) {
      this.reportError(`未保存 · ${errorMessage(error)}`);
      return false;
    }
  }
}
