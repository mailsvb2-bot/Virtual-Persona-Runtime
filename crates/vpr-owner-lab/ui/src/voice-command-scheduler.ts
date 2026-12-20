type PlaybackBarrier = {
  promise: Promise<void>;
  resolve: () => void;
};

// Only the local browser unlock is cancellable here. Provider sends keep
// their delivery semantics and are not overtaken by a newer voice command.
export async function resumeBrowserVoice(resume: () => Promise<void>, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return false;
  let cancel!: () => void;
  const aborted = new Promise<false>((resolve) => { cancel = () => resolve(false); });
  signal.addEventListener("abort", cancel, { once: true });
  let timeout: ReturnType<typeof setTimeout> | undefined;
  const expired = new Promise<never>((_, reject) => {
    timeout = setTimeout(() => reject(new Error("BROWSER_AUDIO_OUTPUT_RESUME_TIMEOUT")), 3_000);
  });
  try {
    return await Promise.race([resume().then(() => !signal.aborted), aborted, expired]);
  } finally {
    clearTimeout(timeout);
    signal.removeEventListener("abort", cancel);
  }
}

// A receipt is evidence, not a provider send. Abandon an unconfirmed local
// receipt instead of retaining the playback barrier indefinitely.
export async function awaitBrowserVoiceReceipt(
  request: (signal: AbortSignal) => Promise<unknown>,
  signal: AbortSignal,
): Promise<boolean> {
  if (signal.aborted) return false;
  const transport = new AbortController();
  let cancel!: () => void;
  const aborted = new Promise<false>((resolve) => {
    cancel = () => { resolve(false); transport.abort(); };
  });
  signal.addEventListener("abort", cancel, { once: true });
  let timeout: ReturnType<typeof setTimeout> | undefined;
  const expired = new Promise<never>((_, reject) => {
    timeout = setTimeout(() => {
      reject(new Error("BROWSER_AUDIO_RECEIPT_TIMEOUT"));
      transport.abort();
    }, 5_000);
  });
  try {
    const received = request(transport.signal).then((receipt) => {
      if (signal.aborted) return false;
      if (!receipt || typeof receipt !== "object" || !("ok" in receipt) || receipt.ok !== true) {
        throw new Error("BROWSER_AUDIO_RECEIPT_UNCONFIRMED");
      }
      return true;
    });
    return await Promise.race([received, aborted, expired]);
  } finally {
    clearTimeout(timeout);
    signal.removeEventListener("abort", cancel);
  }
}

export class PlaybackAwareCommandScheduler<T> {
  private currentPlayback: PlaybackBarrier | null = null;
  private generation = 0;
  private cancellation = new AbortController();
  private pendingCommands = 0;
  private queueTail: Promise<void> = Promise.resolve();

  constructor(private readonly send: (command: T, signal: AbortSignal) => Promise<void>) {}

  get hasActivePlayback(): boolean {
    return this.currentPlayback !== null;
  }

  get hasPendingPlayback(): boolean {
    return this.pendingCommands > 0;
  }

  dispatch(command: T): Promise<boolean> {
    this.pendingCommands += 1;
    const generation = this.generation;
    const signal = this.cancellation.signal;
    let resolveResult!: (sent: boolean) => void;
    let rejectResult!: (error: unknown) => void;
    const result = new Promise<boolean>((resolve, reject) => {
      resolveResult = resolve;
      rejectResult = reject;
    });

    const run = async (): Promise<void> => {
      if (generation !== this.generation) {
        resolveResult(false);
        return;
      }

      let release!: () => void;
      const barrier: PlaybackBarrier = {
        promise: new Promise<void>((done) => {
          release = done;
        }),
        resolve: () => release(),
      };
      this.currentPlayback = barrier;

      try {
        await this.send(command, signal);
        if (generation !== this.generation) {
          if (this.currentPlayback === barrier) {
            this.currentPlayback = null;
            barrier.resolve();
          }
          resolveResult(false);
          return;
        }
        resolveResult(true);
        await barrier.promise;
      } catch (error) {
        if (generation !== this.generation) {
          resolveResult(false);
          return;
        }
        if (this.currentPlayback === barrier) {
          this.currentPlayback = null;
          barrier.resolve();
          // Playback completion may already have released this command.
          if (this.pendingCommands > 0) {
            this.pendingCommands -= 1;
          }
        }
        rejectResult(error);
      }
    };

    const scheduled = this.queueTail.then(run, run);
    this.queueTail = scheduled.then(
      () => undefined,
      () => undefined,
    );
    return result;
  }

  playbackDone(): void {
    const barrier = this.currentPlayback;
    if (!barrier) return;
    this.currentPlayback = null;
    if (this.pendingCommands > 0) this.pendingCommands -= 1;
    barrier.resolve();
  }

  interrupt(): void {
    this.generation += 1;
    this.cancellation.abort();
    this.cancellation = new AbortController();
    this.pendingCommands = 0;
    const barrier = this.currentPlayback;
    this.currentPlayback = null;
    barrier?.resolve();
  }
}
