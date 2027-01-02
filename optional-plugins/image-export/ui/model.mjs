const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const defaultImageOptions = {
  format: "png",
  paper: true,
  width: 1600,
  ratio: "original",
  marks: true,
  watermark: "off",
  footer: "auto",
  title: "",
  fields: ["source", "range", "rate"],
  photo: null,
  photoPosition: 0.5,
  photoInPlot: false,
};

function footerLayout(width, fieldCount, hasTitle) {
  const offset = 106;
  const columns = Math.max(1, Math.min(fieldCount, Math.floor((width - offset - 22) / 100)));
  const rows = Math.ceil(fieldCount / columns);
  return { offset, columns, height: Math.max(hasTitle ? 34 : 28, 13 + rows * 14) };
}
function imageSize(width, height, options) {
  const aspect = options.ratio === "16:9" ? 16 / 9 : options.ratio === "4:5" ? 4 / 5 : null;
  const w = aspect ? Math.max(width, height * aspect) : width;
  const h = aspect ? w / aspect : height;
  const gif = options.format === "gif";
  const scale = Math.min(
    (gif ? 960 : options.width) / w,
    (gif ? 540 : 4096) / h,
    Math.sqrt(8e6 / (w * h)),
  );
  const pixelWidth = Math.max(1, Math.floor(w * scale));
  const pixelHeight = Math.max(1, Math.floor(h * scale));
  return {
    width: pixelWidth,
    height: pixelHeight,
    scale,
    left: Math.max(0, (pixelWidth - width * scale) / 2),
    top: Math.max(0, (pixelHeight - height * scale) / 2),
  };
}

export { defaultImageOptions, footerLayout, imageSize, MAX_IMAGE_BYTES };
