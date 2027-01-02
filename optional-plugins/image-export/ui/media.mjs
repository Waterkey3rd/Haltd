const l = (en, zh) => (document.documentElement.lang === "zh-CN" ? zh : en);
function canvasPng(canvas) {
  return new Promise((resolve, reject) => {
    canvas.toBlob(
      (blob) =>
        blob
          ? resolve(blob)
          : reject(new Error(l("Could not encode PNG", "\u65E0\u6CD5\u7F16\u7801 PNG"))),
      "image/png",
    );
  });
}
function photoDimensions(buffer) {
  const bytes = new DataView(buffer);
  if (
    bytes.byteLength >= 24 &&
    bytes.getUint32(0) === 2303741511 &&
    bytes.getUint32(4) === 218765834 &&
    bytes.getUint32(12) === 1229472850
  ) {
    return [bytes.getUint32(16), bytes.getUint32(20)];
  }
  if (bytes.byteLength < 4 || bytes.getUint16(0) !== 65496) return null;
  let i = 2;
  while (i + 3 < bytes.byteLength && bytes.getUint8(i++) === 255) {
    while (i < bytes.byteLength && bytes.getUint8(i) === 255) i++;
    if (i + 2 >= bytes.byteLength) break;
    const marker = bytes.getUint8(i++);
    if (marker === 218 || marker === 217) break;
    const size = bytes.getUint16(i);
    if (size < 2 || i + size > bytes.byteLength) break;
    if (marker >= 192 && marker <= 207 && ![196, 200, 204].includes(marker) && size >= 8) {
      return [bytes.getUint16(i + 5), bytes.getUint16(i + 3)];
    }
    i += size;
  }
  return null;
}
async function loadPhoto(file) {
  const sizeError = l(
    "Use a JPEG or PNG under 12 MiB and 20 megapixels.",
    "\u8BF7\u9009\u62E9\u5C0F\u4E8E 12 MiB\u30012000 \u4E07\u50CF\u7D20\u7684 JPEG \u6216 PNG\u3002",
  );
  if (file.size > 12 * 1024 * 1024) throw new Error(sizeError);
  const size = photoDimensions(await file.arrayBuffer());
  if (!size || !size[0] || !size[1] || size[0] * size[1] > 2e7) throw new Error(sizeError);
  const bitmap = await createImageBitmap(file);
  const scale = Math.min(1, 2048 / Math.max(bitmap.width, bitmap.height));
  try {
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    const ctx = canvas.getContext("2d", { alpha: false });
    if (!ctx) throw new Error(l("Could not prepare the photo.", "无法处理照片。"));
    ctx.fillStyle = "#546476";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    return await createImageBitmap(canvas);
  } finally {
    bitmap.close();
  }
}

export { canvasPng, loadPhoto };
