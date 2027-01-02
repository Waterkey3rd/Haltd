const url = new URL("./gif-encoder.mjs", import.meta.url);
url.search = new URL(import.meta.url).search;
const codec = import(url);
let encoder;

self.onmessage = async ({ data }) => {
  try {
    if (data.type === "start") {
      const { GifEncoder } = await codec;
      encoder = new GifEncoder(data.width, data.height);
      self.postMessage({ type: "ready" });
    } else if (data.type === "frame") {
      encoder.add(new Uint8Array(data.pixels), data.at);
      self.postMessage({ type: "ready" });
    } else if (data.type === "finish") {
      const blob = encoder.finish(data.at);
      self.postMessage({ type: "result", blob });
    }
  } catch (error) {
    self.postMessage({ type: "error", message: error.message });
  }
};
