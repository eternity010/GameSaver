export interface InvokeRecord {
  command: string;
  args?: Record<string, unknown>;
}

export type InvokeHandler = (
  args?: Record<string, unknown>,
) => unknown | Promise<unknown>;

export type ConfirmHandler = (
  message: string,
  title?: string,
) => boolean | Promise<boolean>;

export type OpenDialogHandler = (
  options?: Record<string, unknown>,
) => string | string[] | null | Promise<string | string[] | null>;

export interface MockDragDropEventPayload {
  type: "enter" | "over" | "drop" | "leave";
  paths?: string[];
  position?: { x: number; y: number };
}

type EventCallback = (event: { event: string; payload: unknown }) => void;
type DragDropCallback = (event: { payload: MockDragDropEventPayload }) => void;

class TauriMockController {
  private commandHandlers = new Map<string, InvokeHandler>();
  private fallbackInvokeHandler: ((command: string, args?: Record<string, unknown>) => unknown | Promise<unknown>) | null = null;
  private eventListeners = new Map<string, Set<EventCallback>>();
  private dragDropListeners = new Set<DragDropCallback>();
  private confirmHandler: ConfirmHandler = () => true;
  private openDialogHandler: OpenDialogHandler = () => null;
  private windowMinimizeHandler: () => void | Promise<void> = () => undefined;

  readonly invocations: InvokeRecord[] = [];
  readonly confirmCalls: Array<{ message: string; title?: string }> = [];
  readonly openDialogCalls: Array<Record<string, unknown> | undefined> = [];
  windowMinimizeCount = 0;

  reset(): void {
    this.commandHandlers.clear();
    this.fallbackInvokeHandler = null;
    this.eventListeners.clear();
    this.dragDropListeners.clear();
    this.confirmHandler = () => true;
    this.openDialogHandler = () => null;
    this.windowMinimizeHandler = () => undefined;
    this.invocations.length = 0;
    this.confirmCalls.length = 0;
    this.openDialogCalls.length = 0;
    this.windowMinimizeCount = 0;
  }

  onInvoke(command: string, handler: InvokeHandler): this {
    this.commandHandlers.set(command, handler);
    return this;
  }

  mockCommands(handlers: Record<string, InvokeHandler>): this {
    for (const [command, handler] of Object.entries(handlers)) {
      this.commandHandlers.set(command, handler);
    }
    return this;
  }

  setFallbackInvoke(
    handler: ((command: string, args?: Record<string, unknown>) => unknown | Promise<unknown>) | null,
  ): this {
    this.fallbackInvokeHandler = handler;
    return this;
  }

  invocationsOf(command: string): InvokeRecord[] {
    return this.invocations.filter((entry) => entry.command === command);
  }

  async invoke<T = unknown>(command: string, args?: Record<string, unknown>): Promise<T> {
    this.invocations.push({ command, args });
    const handler = this.commandHandlers.get(command);
    if (handler) {
      return (await handler(args)) as T;
    }
    if (this.fallbackInvokeHandler) {
      return (await this.fallbackInvokeHandler(command, args)) as T;
    }
    if (command === "report_frontend_error") {
      return undefined as T;
    }
    throw new Error(`Unmocked Tauri command: ${command}`);
  }

  async listen(eventName: string, handler: EventCallback): Promise<() => void> {
    let bucket = this.eventListeners.get(eventName);
    if (!bucket) {
      bucket = new Set();
      this.eventListeners.set(eventName, bucket);
    }
    bucket.add(handler);
    return () => {
      bucket?.delete(handler);
      if (bucket && bucket.size === 0) {
        this.eventListeners.delete(eventName);
      }
    };
  }

  emit(eventName: string, payload?: unknown): void {
    const bucket = this.eventListeners.get(eventName);
    if (!bucket) return;
    for (const listener of [...bucket]) {
      listener({ event: eventName, payload });
    }
  }

  listenerCount(eventName: string): number {
    return this.eventListeners.get(eventName)?.size ?? 0;
  }

  async onDragDropEvent(handler: DragDropCallback): Promise<() => void> {
    this.dragDropListeners.add(handler);
    return () => {
      this.dragDropListeners.delete(handler);
    };
  }

  emitDragDrop(payload: MockDragDropEventPayload): void {
    for (const listener of [...this.dragDropListeners]) {
      listener({ payload });
    }
  }

  setConfirmResult(result: boolean): this {
    this.confirmHandler = () => result;
    return this;
  }

  setConfirmHandler(handler: ConfirmHandler): this {
    this.confirmHandler = handler;
    return this;
  }

  async confirm(message: string, title?: string): Promise<boolean> {
    this.confirmCalls.push({ message, title });
    return await this.confirmHandler(message, title);
  }

  setOpenDialogResult(result: string | string[] | null): this {
    this.openDialogHandler = () => result;
    return this;
  }

  setOpenDialogHandler(handler: OpenDialogHandler): this {
    this.openDialogHandler = handler;
    return this;
  }

  async openDialog(options?: Record<string, unknown>): Promise<string | string[] | null> {
    this.openDialogCalls.push(options);
    return await this.openDialogHandler(options);
  }

  setWindowMinimizeHandler(handler: () => void | Promise<void>): this {
    this.windowMinimizeHandler = handler;
    return this;
  }

  async minimizeWindow(): Promise<void> {
    this.windowMinimizeCount++;
    await this.windowMinimizeHandler();
  }
}

export const tauriMock = new TauriMockController();
