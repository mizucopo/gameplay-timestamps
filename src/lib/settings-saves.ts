export class SettingsSaves<Field> {
  private readonly pending = new Map<Field, string>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private active: Promise<void> | undefined;

  constructor(private readonly save: (field: Field, value: string) => Promise<void>) {}

  edit(field: Field, value: string): void {
    this.pending.set(field, value);
    clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.flush(), 350);
  }

  isPending(field: Field): boolean {
    return this.pending.has(field);
  }

  async flush(): Promise<void> {
    clearTimeout(this.timer);
    while (this.active) {
      await this.active;
    }
    const batch = [...this.pending];
    this.pending.clear();
    if (!batch.length) {
      return;
    }
    this.active = this.saveBatch(batch).finally(() => {
      this.active = undefined;
    });
    await this.active;
  }

  private async saveBatch(batch: [Field, string][]): Promise<void> {
    for (const [field, value] of batch) {
      if (!this.pending.has(field)) {
        await this.save(field, value);
      }
    }
  }
}
