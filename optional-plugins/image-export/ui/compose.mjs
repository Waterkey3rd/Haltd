const asset = (name) => {
  const url = new URL(name, import.meta.url);
  url.search = new URL(import.meta.url).search;
  return url;
};
const { footerLayout, imageSize } = await import(asset("./model.mjs"));
const PAD = 22;
const LEGEND = 24;
const AXIS = 24;
function loadImageLogo() {
  const logo = new Image();
  logo.src = asset("./watermark.svg");
  return logo.decode().then(() => logo);
}
function canvasContext(canvas) {
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas 2D is unavailable");
  return ctx;
}
function resize(canvas, width, height) {
  const w = Math.max(1, Math.round(width));
  const h = Math.max(1, Math.round(height));
  if (canvas.width !== w) canvas.width = w;
  if (canvas.height !== h) canvas.height = h;
}
function label(ctx, text, x, y, width) {
  if (width <= 0) return;
  if (ctx.measureText(text).width > width) {
    const chars = Array.from(text);
    let lo = 0;
    let hi = chars.length;
    while (hi - lo > 1) {
      const mid = Math.floor((lo + hi) / 2);
      if (ctx.measureText(chars.slice(0, mid).join("") + "\u2026").width <= width) lo = mid;
      else hi = mid;
    }
    text = chars.slice(0, lo).join("") + "\u2026";
  }
  ctx.fillText(text, x, y, width);
}
function photoCover(ctx, photo, width, height, position, top = 0) {
  const scale = Math.max(width / photo.width, height / photo.height);
  const w = photo.width * scale;
  const h = photo.height * scale;
  ctx.drawImage(photo, (width - w) * position, (height - h) * position - top, w, h);
}
function createComposer() {
  const out = document.createElement("canvas");
  const overlay = document.createElement("canvas");
  const footer = document.createElement("canvas");
  const mask = document.createElement("canvas");
  const backdrop = document.createElement("canvas");
  let footerKey = "";
  let backdropPhoto;
  let backdropKey = "";

  function paintBackdrop(options, theme) {
    const key = JSON.stringify([
      out.width,
      out.height,
      options.photoPosition,
      theme.bg,
      theme.isLight,
    ]);
    if (backdropPhoto === options.photo && backdropKey === key) return;
    backdropPhoto = options.photo;
    backdropKey = key;
    const ratio = Math.min(1, 1200 / Math.max(out.width, out.height));
    resize(backdrop, out.width * ratio, out.height * ratio);
    const ctx = canvasContext(backdrop);
    ctx.fillStyle = theme.bg;
    ctx.fillRect(0, 0, backdrop.width, backdrop.height);
    ctx.save();
    ctx.globalAlpha = theme.isLight ? 0.18 : 0.25;
    ctx.filter = "blur(5px)";
    photoCover(ctx, options.photo, backdrop.width, backdrop.height, options.photoPosition);
    ctx.restore();
  }

  function paintFooter(
    fields,
    layout,
    options,
    logo,
    theme,
    scale,
    width,
    staticFields,
    sharedPhoto,
  ) {
    const { height, columns, offset } = layout;
    const light =
      options.footer === "light" ||
      ((options.footer === "auto" || options.footer === "theme" || options.footer === "letters") &&
        theme.isLight);
    const fill = options.footer === "theme" ? theme.plotBg : light ? "#f7f9fc" : "#202733";
    const ink = options.footer === "photo" || !light ? "#f7f9fc" : "#192838";
    const key = JSON.stringify([
      width,
      height,
      scale,
      fill,
      ink,
      fields,
      options.title,
      options.footer,
      options.photoPosition,
      options.watermark,
      sharedPhoto ? out.height : 0,
    ]);
    if (staticFields && footerKey === key) return;
    footerKey = key;
    resize(footer, width * scale, height * scale);
    resize(mask, footer.width, footer.height);
    const ctx = canvasContext(footer);
    const text = canvasContext(mask);
    ctx.resetTransform();
    text.resetTransform();
    ctx.clearRect(0, 0, footer.width, footer.height);
    text.clearRect(0, 0, mask.width, mask.height);
    ctx.fillStyle = fill;
    ctx.fillRect(0, 0, footer.width, footer.height);
    const photoHeight = sharedPhoto ? out.height : footer.height;
    const photoTop = photoHeight - footer.height;
    if (options.photo && options.footer === "photo") {
      ctx.save();
      ctx.filter = `blur(${Math.max(0.5, 1.2 * scale)}px)`;
      photoCover(ctx, options.photo, footer.width, photoHeight, options.photoPosition, photoTop);
      ctx.restore();
      ctx.fillStyle = "rgba(9, 19, 33, 0.64)";
      ctx.fillRect(0, 0, footer.width, footer.height);
    }
    text.setTransform(scale, 0, 0, scale, 0, 0);
    text.fillStyle = "#fff";
    const title = options.watermark === "info" ? options.title.trim() : "";
    if (logo) text.drawImage(logo, PAD, title ? (height - 26) / 2 : (height - 15) / 2, 52, 15);
    if (title) {
      text.font = "500 8.5px system-ui, sans-serif";
      label(
        text,
        title,
        PAD,
        (height + 25) / 2,
        fields.length ? offset - PAD - 8 : width - 2 * PAD,
      );
    }
    const columnWidth = (width - offset - PAD) / columns;
    const rows = Math.ceil(fields.length / columns);
    const firstBaseline = (height - (rows - 1) * 14) / 2 + 3.5;
    fields.forEach((field, i) => {
      const x = offset + (i % columns) * columnWidth;
      const y = firstBaseline + Math.floor(i / columns) * 14;
      text.font = "500 8.5px system-ui, sans-serif";
      const labelWidth = Math.min(text.measureText(field.label).width, columnWidth * 0.42);
      label(text, field.label, x, y, labelWidth);
      text.font = "600 10px system-ui, sans-serif";
      label(text, field.value, x + labelWidth + 5, y, columnWidth - labelWidth - 12);
    });
    text.resetTransform();
    text.globalCompositeOperation = "source-in";
    if (options.photo && options.footer === "letters") {
      photoCover(text, options.photo, mask.width, photoHeight, options.photoPosition, photoTop);
      text.globalCompositeOperation = "source-atop";
      text.fillStyle = light ? "rgba(0,0,0,.52)" : "rgba(255,255,255,.59)";
      text.fillRect(0, 0, mask.width, mask.height);
    } else {
      text.fillStyle = ink;
      text.fillRect(0, 0, mask.width, mask.height);
    }
    text.globalCompositeOperation = "source-over";
    ctx.drawImage(mask, 0, 0);
  }
  return (frame, options, logo, recording = false, preparedAt = new Date()) => {
    const current = frame.theme;
    const paper = options.paper && options.format === "png";
    const theme = paper ? frame.paperTheme : current;
    const trackAxis = frame.drawTimeAxis ? AXIS : 0;
    const w = Math.max(348, ...frame.plots.map((plot) => plot.width + 2 * PAD));
    const watermark = options.watermark !== "off";
    const info = options.watermark === "info";
    const fields = info
      ? [
          ...frame.fields,
          {
            id: "date",
            label: document.documentElement.lang === "zh-CN" ? "导出时间" : "Exported",
            value: preparedAt.toISOString().replace("T", " ").slice(0, 16) + " UTC",
          },
        ]
      : [];
    const visibleFields = fields.filter(
      (field) => options.fields.includes(field.id) && (!recording || !field.moving),
    );
    const layout = footerLayout(w, visibleFields.length, info && Boolean(options.title.trim()));
    const sharedPhoto = Boolean(
      watermark &&
        options.photo &&
        options.photoInPlot &&
        (options.footer === "photo" || options.footer === "letters"),
    );
    const footerHeight = watermark ? layout.height : 0;
    const frameHeight =
      46 +
      trackAxis +
      frame.plots.reduce((sum, plot) => sum + plot.height + LEGEND + 8, 0) +
      frame.notes.length * 16 +
      PAD +
      footerHeight;
    const box = imageSize(w, frameHeight, options);
    resize(out, box.width, box.height);
    const ctx = canvasContext(out);
    ctx.resetTransform();
    ctx.fillStyle = theme.bg;
    ctx.fillRect(0, 0, out.width, out.height);
    if (sharedPhoto) {
      paintBackdrop(options, theme);
      ctx.drawImage(backdrop, 0, 0, out.width, out.height);
    }
    ctx.setTransform(box.scale, 0, 0, box.scale, box.left, box.top);
    ctx.fillStyle = theme.axisStroke;
    ctx.font = "650 17px system-ui, sans-serif";
    label(
      ctx,
      !watermark && options.title.trim() ? options.title.trim() : frame.title,
      PAD,
      32,
      w - 2 * PAD,
    );
    const paletteMap = new Map();
    const recolor = (color) => {
      const previous = paletteMap.get(color);
      if (previous) return previous;
      const mapped = theme.palette[paletteMap.size % theme.palette.length];
      paletteMap.set(color, mapped);
      return mapped;
    };
    let y = 46;
    for (const plot of frame.plots) {
      const x = (w - plot.width) / 2;
      let lx = x;
      for (const trace of plot.legend) {
        const remaining = x + plot.width - lx;
        if (remaining < 48) {
          ctx.fillStyle = theme.axisStroke;
          label(ctx, "\u2026", lx, y + 14, remaining);
          break;
        }
        ctx.fillStyle = paper ? recolor(trace.color) : trace.color;
        ctx.fillRect(lx, y + 8, 8, 4);
        ctx.fillStyle = theme.axisStroke;
        ctx.font = "600 11px system-ui, sans-serif";
        const labelWidth = Math.min(remaining - 20, ctx.measureText(trace.label).width);
        label(ctx, trace.label, lx + 12, y + 14, labelWidth);
        lx += labelWidth + 22;
      }
      y += LEGEND;
      ctx.save();
      ctx.translate(x, y);
      plot.draw(ctx, overlay, box.scale, paper, options.marks, recording, sharedPhoto);
      ctx.restore();
      y += plot.height + 8;
    }
    if (frame.drawTimeAxis) {
      const plot = frame.plots[0];
      ctx.save();
      ctx.translate((w - plot.width) / 2, y);
      frame.drawTimeAxis(ctx, paper, options.marks);
      ctx.restore();
      y += trackAxis;
    }
    ctx.fillStyle = theme.axisStroke;
    ctx.font = "11px system-ui, sans-serif";
    for (const note of frame.notes) {
      y += 16;
      label(ctx, note, PAD, y, w - 2 * PAD);
    }
    if (watermark) {
      const fullWidth = box.width / box.scale;
      paintFooter(
        visibleFields,
        layout,
        options,
        logo,
        theme,
        box.scale,
        fullWidth,
        recording,
        sharedPhoto,
      );
      ctx.resetTransform();
      ctx.drawImage(footer, 0, out.height - footer.height);
    }
    return out;
  };
}

export { createComposer, loadImageLogo };
