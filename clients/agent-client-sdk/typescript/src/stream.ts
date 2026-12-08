export async function waitForSseRetry(
  ms: number,
  signal: AbortSignal,
  sleep?: (ms: number) => Promise<void>,
): Promise<void> {
  if (signal.aborted) return;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let finish!: () => void;
  const cancelled = new Promise<void>((resolve) => {
    finish = resolve;
  });
  signal.addEventListener("abort", finish, { once: true });
  try {
    if (sleep) await Promise.race([cancelled, sleep(ms)]);
    else {
      timer = setTimeout(finish, ms);
      await cancelled;
    }
  } finally {
    clearTimeout(timer);
    signal.removeEventListener("abort", finish);
  }
}
