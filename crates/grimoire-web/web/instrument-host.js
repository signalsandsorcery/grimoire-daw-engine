// Worker instrument host (MIT, main thread): glitch-free preset changes for a web instrument.
//
// Each preset runs in its own Worker (instrument-worker.js) rendering ahead into an Aethergate AudioRing. To
// change preset, a new Worker loads it while the old one keeps playing; once the new ring is filled, the
// worklet crossfades to it and the old Worker is stopped. The audio thread never parses a preset.
//
// Needs a cross-origin-isolated page (COOP: same-origin, COEP: require-corp) for SharedArrayBuffer, and the
// worklet to have the Aethergate ring module added (audioWorklet.addModule(ringUrl)) and to handle
// { type: "instrumentRing", ring, id }, reporting { type: "instrumentRingRetired", ids }; pass those messages to
// handleMessage(). Latency is the ring target (default 512 frames, about 11 ms at 48 kHz).

export class WorkerInstrumentHost {
  /**
   * @param o.ring        the Aethergate ring module (import(ringUrl))
   * @param o.ringUrl     its URL, for the Workers
   * @param o.port        the worklet node's MessagePort
   * @param o.workerUrl   URL of instrument-worker.js
   * @param o.registerUrl URL of the instrument's registration module (loaded at runtime, never bundled)
   * @param o.id          the instrument's registry id
   * @param o.wasmModule  compiled WebAssembly.Module of the instrument
   */
  constructor(o) {
    if (typeof SharedArrayBuffer === "undefined" || (typeof crossOriginIsolated !== "undefined" && !crossOriginIsolated)) {
      throw new Error("Worker instruments need a cross-origin-isolated page (COOP: same-origin, COEP: require-corp)");
    }
    this.o = { targetFrames: 512, ringFrames: 4096, polyphony: 16, ...o };
    this.createWorker = o.createWorker || ((url) => new Worker(url, { type: "module" }));
    this.generation = 0;
    this.live = new Map(); // id -> { worker, events }
    this.current = null; // id whose events get new MIDI
    this.held = new Map(); // "channel:key" -> [status, key, velocity]
  }

  startMessage(extra) {
    const o = this.o;
    return {
      ringUrl: o.ringUrl,
      registerUrl: o.registerUrl,
      slotUrl: o.slotUrl,
      id: o.id,
      wasmModule: o.wasmModule,
      sampleRate: o.sampleRate,
      polyphony: o.polyphony,
      ...extra,
    };
  }

  /** Runs `msg` on a fresh Worker and resolves with its first reply of type `want`. */
  spawn(msg, want) {
    const worker = this.createWorker(this.o.workerUrl);
    const reply = new Promise((resolve, reject) => {
      worker.onmessage = (ev) => {
        const m = ev.data || {};
        if (m.type === want) resolve(m);
        else if (m.type === "error") reject(new Error(m.message));
        else if (m.type === "fault" && this.o.onFault) this.o.onFault(m.message);
      };
      worker.onerror = (e) => reject(e instanceof Error ? e : new Error(e.message || "worker failed"));
    });
    worker.postMessage(msg);
    return { worker, reply };
  }

  /**
   * Loads `preset` (ArrayBuffer) on a new Worker and crossfades to it once filled. Resolves with the Worker's
   * ready report, plus `superseded: true` if a later loadPreset won meanwhile (this one is then discarded).
   */
  async loadPreset(preset, { assets = [], polyphony } = {}) {
    const { ring, ringFrames, targetFrames } = this.o;
    const id = ++this.generation;
    const ringSab = ring.createAudioRingBuffer(ringFrames);
    const eventsSab = ring.createEventRingBuffer(1024);
    const msg = this.startMessage({ type: "start", ring: ringSab, events: eventsSab, preset, assets, targetFrames });
    if (polyphony) msg.polyphony = polyphony;
    const { worker, reply } = this.spawn(msg, "ready");
    let ready;
    try {
      ready = await reply;
    } catch (e) {
      worker.terminate();
      throw e;
    }
    if (id !== this.generation) {
      worker.postMessage({ type: "stop" });
      return { ...ready, superseded: true };
    }
    const events = new ring.EventRing(eventsSab);
    // Notes still held carry over onto the new sound.
    for (const [status, key, velocity] of this.held.values()) events.push(ring.ASAP, status, key, velocity);
    this.live.set(id, { worker, events });
    this.current = id;
    this.o.port.postMessage({ type: "instrumentRing", ring: ringSab, id });
    return { ...ready, id };
  }

  /** Sends one MIDI 1.0 message to the instrument being heard (or about to be). */
  midi(status, data1, data2, frame = this.o.ring.ASAP) {
    const type = status & 0xf0;
    const k = `${status & 0x0f}:${data1}`;
    if (type === 0x90 && data2 > 0) this.held.set(k, [status, data1, data2]);
    else if (type === 0x80 || type === 0x90) this.held.delete(k);
    else if (type === 0xb0 && (data1 === 123 || data1 === 120)) this.held.clear();
    const live = this.live.get(this.current);
    return live ? live.events.push(frame, status, data1, data2) : false;
  }

  noteOn(key, velocity = 100, channel = 0) {
    return this.midi(0x90 | channel, key, velocity);
  }

  noteOff(key, channel = 0) {
    return this.midi(0x80 | channel, key, 0);
  }

  /** Pass the worklet's messages here; returns true if it was one of this host's. */
  handleMessage(msg) {
    if (!msg || msg.type !== "instrumentRingRetired") return false;
    for (const id of msg.ids) this.retire(id);
    return true;
  }

  retire(id) {
    const live = this.live.get(id);
    if (!live) return;
    this.live.delete(id);
    live.worker.postMessage({ type: "stop" });
  }

  /**
   * Renders `seconds` of `preset` offline on its own Worker (a track freeze/bounce) without touching what is
   * playing. `events`: [[frame, status, data1, data2], ...]. Resolves with { left, right, renderMs }.
   */
  async freeze(preset, seconds, events = [], { assets = [] } = {}) {
    const { worker, reply } = this.spawn(this.startMessage({ type: "freeze", preset, assets, seconds, events }), "frozen");
    try {
      return await reply;
    } finally {
      worker.terminate();
    }
  }

  /**
   * Fades the instrument out (the worklet's "instrumentStop") and drops any load still in flight; the Workers stop
   * once the worklet reports their rings retired. A later loadPreset starts it again. Use it when the track is
   * frozen or muted for good.
   */
  stop() {
    this.generation++;
    this.held.clear();
    this.current = null;
    this.o.port.postMessage({ type: "instrumentStop" });
  }

  /** Stops every Worker; the worklet keeps whatever it holds silent once the rings close. */
  dispose() {
    for (const id of [...this.live.keys()]) this.retire(id);
    this.current = null;
  }
}
