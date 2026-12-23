// Test support (MIT): runs a browser-style module Worker script (global onmessage/postMessage/close) on a Node
// worker thread, so instrument-worker.js is tested unchanged.
import { Worker, parentPort, workerData, isMainThread } from "node:worker_threads";
import { fileURLToPath } from "node:url";

if (!isMainThread && workerData && workerData.__webWorkerUrl) {
  const queued = [];
  let handler = null;
  Object.defineProperty(globalThis, "onmessage", {
    get: () => handler,
    set: (f) => {
      handler = f;
      while (handler && queued.length) handler({ data: queued.shift() });
    },
    configurable: true,
  });
  globalThis.postMessage = (m, transfer) => parentPort.postMessage(m, transfer);
  globalThis.close = () => process.exit(0);
  parentPort.on("message", (data) => (handler ? handler({ data }) : queued.push(data)));
  await import(workerData.__webWorkerUrl);
}

/** A Worker with the browser's interface (onmessage, onerror, postMessage, terminate) over worker_threads. */
export class NodeWebWorker {
  constructor(url) {
    this.w = new Worker(fileURLToPath(import.meta.url), { workerData: { __webWorkerUrl: String(url) } });
    this.onmessage = null;
    this.onerror = null;
    this.w.on("message", (data) => this.onmessage && this.onmessage({ data }));
    this.w.on("error", (e) => this.onerror && this.onerror(e));
  }
  postMessage(m, transfer) {
    this.w.postMessage(m, transfer);
  }
  terminate() {
    return this.w.terminate();
  }
}
