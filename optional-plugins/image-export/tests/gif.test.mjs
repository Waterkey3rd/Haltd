import assert from "node:assert/strict";
import test from "node:test";
import { GifEncoder } from "../ui/gif-encoder.mjs";

// Decode GIF image blocks with an independent LZW reader so this catches
// wrong code widths and dictionary resets as well as malformed framing.
function decodeFrames(bytes) {
  assert.equal(new TextDecoder().decode(bytes.subarray(0, 6)), "GIF89a");
  let offset = 13 + 768;
  const frames = [];
  let delay = 0;
  while (bytes[offset] !== 0x3b) {
    const kind = bytes[offset++];
    if (kind === 0x21) {
      const label = bytes[offset++];
      if (label === 0xf9) delay = bytes[offset + 2] | (bytes[offset + 3] << 8);
      while (bytes[offset]) offset += 1 + bytes[offset];
      offset++;
      continue;
    }
    assert.equal(kind, 0x2c);
    offset += 9;
    assert.equal(bytes[offset++], 8);
    const data = [];
    while (bytes[offset]) {
      const length = bytes[offset++];
      data.push(...bytes.subarray(offset, offset + length));
      offset += length;
    }
    offset++;

    let shift = 0;
    let width = 9;
    let next = 258;
    let codes = new Map();
    let previous;
    const pixels = [];
    for (;;) {
      const byte = shift >>> 3;
      assert.ok(shift + width <= data.length * 8);
      const bits = data[byte] | (data[byte + 1] << 8) | (data[byte + 2] << 16);
      const code = (bits >>> (shift & 7)) & ((1 << width) - 1);
      shift += width;
      if (code === 257) break;
      if (code === 256) {
        width = 9;
        next = 258;
        codes = new Map();
        previous = undefined;
        continue;
      }
      const entry =
        code < 256
          ? [code]
          : (codes.get(code) ??
            (code === next && previous ? [...previous, previous[0]] : undefined));
      assert.ok(entry);
      pixels.push(...entry);
      if (previous && next < 4096) {
        codes.set(next++, [...previous, entry[0]]);
        if (width < 12 && next === 1 << width) width++;
      }
      previous = entry;
    }
    frames.push({ delay, pixels });
  }
  return frames;
}

test("GIF pixels and irregular frame delays survive dictionary growth and resets", async () => {
  const width = 192;
  const height = 128;
  const rgba = new Uint8Array(width * height * 4);
  const encoder = new GifEncoder(width, height);
  const expected = [];
  let seed = 11;
  for (const [at, delay] of [
    [0, 10],
    [10, 14],
    [24, 8],
  ]) {
    const pixels = [];
    for (let i = 0; i < rgba.length; i += 4) {
      seed = (Math.imul(1664525, seed) + 1013904223) >>> 0;
      const index = (seed >>> 12) % 216;
      const r = Math.floor(index / 36) * 51;
      const g = (Math.floor(index / 6) % 6) * 51;
      const b = (index % 6) * 51;
      rgba.set([r, g, b, 255], i);
      pixels.push(r === g && g === b ? 216 + Math.round((r * 39) / 255) : index);
    }
    encoder.add(rgba, at);
    expected.push({ delay, pixels });
  }
  const blob = encoder.finish(32);
  assert.equal(blob.type, "image/gif");
  assert.deepEqual(decodeFrames(new Uint8Array(await blob.arrayBuffer())), expected);
});
