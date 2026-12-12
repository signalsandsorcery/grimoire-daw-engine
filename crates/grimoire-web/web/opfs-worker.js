// Dedicated Web Worker for durable browser OPFS persistence (`navigator.storage.getDirectory()`).
self.onmessage = async (ev) => {
  const { id, op, filename, payload } = ev.data || {};
  try {
    const root = await navigator.storage.getDirectory();
    const handle = await root.getFileHandle(filename || "session.json", { create: true });

    if (op === "write") {
      const bytes = new TextEncoder().encode(payload || "{}");
      if (typeof handle.createSyncAccessHandle === "function") {
        const sync = await handle.createSyncAccessHandle();
        sync.truncate(0);
        sync.write(bytes, { at: 0 });
        sync.flush();
        sync.close();
      } else {
        const writable = await handle.createWritable();
        await writable.write(bytes);
        await writable.close();
      }
      self.postMessage({ id, ok: true, bytes: bytes.length });
    } else if (op === "read") {
      const file = await handle.getFile();
      const text = await file.text();
      self.postMessage({ id, ok: true, payload: text });
    }
  } catch (err) {
    self.postMessage({ id, ok: false, error: String(err) });
  }
};
