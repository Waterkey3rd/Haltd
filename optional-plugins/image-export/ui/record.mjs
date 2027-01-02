export function recordGif(draw, durationMs, signal, onTick) {
  let stop = () => {};
  const result = new Promise((resolve, reject) => {
    if (signal.aborted) {
      reject(signal.reason);
      return;
    }
    const workerUrl = new URL("./gif.worker.mjs", import.meta.url);
    workerUrl.search = new URL(import.meta.url).search;
    const worker = new Worker(workerUrl, { type: "module" });
    let timer;
    let busy = true;
    let finishing = false;
    let stoppedAt = null;
    let startedAt = null;
    let lastFrame = -Infinity;
    let frames = 0;
    let width;
    let height;
    const cleanup = () => {
      clearInterval(timer);
      clearTimeout(watchdog);
      signal.removeEventListener("abort", abort);
      worker.terminate();
    };
    const fail = (error) => {
      cleanup();
      reject(error);
    };
    const abort = () => fail(signal.reason);
    const watchdog = setTimeout(() => fail(new Error("GIF encoder timed out")), durationMs + 12000);

    const tick = () => {
      if (finishing) return;
      const now = performance.now();
      const elapsed = startedAt === null ? 0 : now - startedAt;
      onTick(Math.max(0, durationMs - elapsed));
      if ((elapsed >= durationMs || stoppedAt !== null || frames >= 50) && frames) {
        if (busy) return;
        finishing = true;
        clearInterval(timer);
        worker.postMessage({
          type: "finish",
          at: Math.round(Math.min(durationMs, stoppedAt ?? elapsed) / 10),
        });
        return;
      }
      if (busy || now - lastFrame < 99) return;

      try {
        const canvas = draw();
        if (canvas.width !== width || canvas.height !== height)
          throw new Error("Chart layout changed");
        const pixels = canvas.getContext("2d").getImageData(0, 0, width, height).data.buffer;
        if (startedAt === null) startedAt = now;
        lastFrame = now;
        frames++;
        busy = true;
        worker.postMessage({ type: "frame", pixels, at: Math.round(elapsed / 10) }, [pixels]);
      } catch (error) {
        fail(error);
      }
    };
    stop = () => {
      stoppedAt = startedAt === null ? 0 : performance.now() - startedAt;
      tick();
    };
    worker.onmessage = ({ data }) => {
      if (data.type === "ready") {
        busy = false;
        tick();
      } else if (data.type === "result") {
        cleanup();
        resolve({ blob: data.blob, width, height });
      } else if (data.type === "error") {
        fail(new Error(data.message));
      }
    };
    worker.onerror = (event) => fail(new Error(event.message || "GIF encoder is unavailable"));
    signal.addEventListener("abort", abort, { once: true });

    try {
      ({ width, height } = draw());
      worker.postMessage({ type: "start", width, height });
      timer = setInterval(tick, 20);
    } catch (error) {
      fail(error);
    }
  });
  return { result, stop: () => stop() };
}
