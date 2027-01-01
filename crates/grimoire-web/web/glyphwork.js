// The functions of Glyphwork that the two pages use, so that a clone of this repository serves them without another
// one beside it. From https://github.com/signalsandsorcery/glyphwork-audio-ui (src/index.ts, commit 1d543fb), MIT:
// the licence of this repository, whose text is in LICENSE.

/** Resolves the visual status of a trigger pad. */
export function triggerPadStatus(themeId, activeTheme, pendingTheme) {
  if (pendingTheme === themeId) return "pending";
  if (activeTheme === themeId) return "active";
  return "idle";
}

/** Downsamples mono `samples` into `bucketCount` min/max peak buckets. */
export function downsamplePeaks(samples, bucketCount) {
  const count = Math.max(0, Math.floor(bucketCount));
  if (count === 0 || samples.length === 0) return [];
  const buckets = new Array(count);
  const step = samples.length / count;
  for (let b = 0; b < count; b++) {
    const start = Math.floor(b * step);
    const end = Math.max(start + 1, Math.min(samples.length, Math.floor((b + 1) * step)));
    let min = Infinity;
    let max = -Infinity;
    for (let i = start; i < end; i++) {
      const v = samples[i];
      if (Number.isFinite(v)) {
        if (v < min) min = v;
        if (v > max) max = v;
      }
    }
    buckets[b] = min <= max ? { min, max } : { min: 0, max: 0 };
  }
  return buckets;
}

/** Converts linear amplitude to dBFS (clamped at -100 dBFS). */
export function linearToDbfs(linear) {
  if (!Number.isFinite(linear) || linear <= 1e-5) return -100;
  return Math.max(-100, 20 * Math.log10(linear));
}

/** Normalizes dBFS in [-60, 0] to a 0..1 meter bar fill ratio. */
export function meterFillRatio(linear, floorDb = -60) {
  const db = linearToDbfs(linear);
  if (db <= floorDb) return 0;
  if (db >= 0) return 1;
  return (db - floorDb) / -floorDb;
}

/** Formats a transport position as `BAR.BEAT @ BPM`. */
export function formatTransport(state) {
  return `${state.bar}.${state.beat} @ ${state.bpm.toFixed(1)} BPM`;
}
