export function element<T extends HTMLElement>(id: string, type: new () => T): T {
  const found = document.getElementById(id);
  if (!(found instanceof type)) {
    throw new Error(`Required editor element is missing: ${id}`);
  }
  return found;
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
