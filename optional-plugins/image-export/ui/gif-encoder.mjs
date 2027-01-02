const LIMIT = 8 * 1024 * 1024;
const CLEAR = 256;
const END = 257;

function palette() {
  const rgb = new Uint8Array(256 * 3);
  for (let i = 0; i < 216; i++) {
    rgb.set([Math.floor(i / 36) * 51, (Math.floor(i / 6) % 6) * 51, (i % 6) * 51], i * 3);
  }
  for (let i = 0; i < 40; i++) {
    const gray = Math.round((i * 255) / 39);
    rgb.set([gray, gray, gray], (216 + i) * 3);
  }
  return rgb;
}

function indexed(rgba, i) {
  const r = rgba[i];
  const g = rgba[i + 1];
  const b = rgba[i + 2];
  if (Math.max(r, g, b) - Math.min(r, g, b) <= 13) {
    return 216 + Math.round(((r + g + b) * 39) / 765);
  }
  return Math.round(r / 51) * 36 + Math.round(g / 51) * 6 + Math.round(b / 51);
}

function compress(rgba) {
  const data = new Uint8Array(Math.ceil((rgba.length * 3) / 8) + 16);
  const dict = new Map();
  let next = 258;
  let size = 9;
  let bits = 0;
  let bitCount = 0;
  let length = 0;
  const put = (code) => {
    bits |= code << bitCount;
    bitCount += size;
    while (bitCount >= 8) {
      data[length++] = bits & 255;
      bits >>>= 8;
      bitCount -= 8;
    }
  };

  put(CLEAR);
  let prefix = indexed(rgba, 0);
  for (let i = 4; i < rgba.length; i += 4) {
    const value = indexed(rgba, i);
    const key = prefix * 256 + value;
    const found = dict.get(key);
    if (found !== undefined) {
      prefix = found;
      continue;
    }
    put(prefix);
    if (next === 4096) {
      put(CLEAR);
      dict.clear();
      next = 258;
      size = 9;
    } else {
      // The decoder adds each dictionary entry one emitted code later.
      if (next === 1 << size) size++;
      dict.set(key, next++);
    }
    prefix = value;
  }
  put(prefix);
  if (size < 12 && next === 1 << size) size++;
  put(END);
  if (bitCount) data[length++] = bits;
  return data.subarray(0, length);
}

const word = (n) => [n & 255, (n >>> 8) & 255];

export class GifEncoder {
  constructor(width, height) {
    if (
      !Number.isInteger(width) ||
      !Number.isInteger(height) ||
      width < 1 ||
      height < 1 ||
      width > 960 ||
      height > 540
    ) {
      throw new Error("Invalid GIF dimensions");
    }
    this.width = width;
    this.height = height;
    this.parts = [
      new Uint8Array([71, 73, 70, 56, 57, 97, ...word(width), ...word(height), 0xf7, 0, 0]),
      palette(),
      new Uint8Array([0x21, 0xff, 11, 78, 69, 84, 83, 67, 65, 80, 69, 50, 46, 48, 3, 1, 0, 0, 0]),
    ];
    this.bytes = this.parts.reduce((sum, part) => sum + part.length, 1);
    this.pending = null;
    this.frames = 0;
  }

  add(rgba, centiseconds) {
    if (rgba.length !== this.width * this.height * 4 || this.frames >= 50)
      throw new Error("Invalid GIF frame");
    this.flush(centiseconds);
    this.pending = { data: compress(rgba), at: centiseconds };
    this.frames++;
  }

  flush(end) {
    if (!this.pending) return;
    const { data, at } = this.pending;
    const delay = Math.max(1, Math.min(65535, end - at));
    const head = new Uint8Array([
      0x21,
      0xf9,
      4,
      4,
      ...word(delay),
      0,
      0,
      0x2c,
      0,
      0,
      0,
      0,
      ...word(this.width),
      ...word(this.height),
      0,
      8,
    ]);
    const tail = new Uint8Array(data.length + Math.ceil(data.length / 255) + 1);
    let offset = 0;
    for (let i = 0; i < data.length; i += 255) {
      const block = data.subarray(i, i + 255);
      tail[offset++] = block.length;
      tail.set(block, offset);
      offset += block.length;
    }
    this.bytes += head.length + tail.length;
    if (this.bytes > LIMIT) throw new Error("GIF exceeds the 8 MiB limit");
    this.parts.push(head, tail);
    this.pending = null;
  }

  finish(centiseconds) {
    if (!this.pending) throw new Error("No GIF frames were captured");
    this.flush(centiseconds);
    return new Blob([...this.parts, new Uint8Array([0x3b])], { type: "image/gif" });
  }
}
