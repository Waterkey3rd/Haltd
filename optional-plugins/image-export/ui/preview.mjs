const asset = (name) => {
  const url = new URL(name, import.meta.url);
  url.search = new URL(import.meta.url).search;
  return url;
};
const [
  { createComposer, loadImageLogo },
  { canvasPng, loadPhoto },
  { defaultImageOptions, MAX_IMAGE_BYTES },
] = await Promise.all([
  import(asset("./compose.mjs")),
  import(asset("./media.mjs")),
  import(asset("./model.mjs")),
]);

const l = (en, zh) => (document.documentElement.lang === "zh-CN" ? zh : en);
const message = (error) => (error instanceof Error ? error.message : String(error));
const control = (name, label, choices) =>
  "<label>" +
  label +
  '<select name="' +
  name +
  '">' +
  choices.map(([value, label]) => '<option value="' + value + '">' + label + "</option>").join("") +
  "</select></label>";
const durationLimit = 5000;

export function openPreview(host, kind, trackName) {
  const dialog = document.createElement("dialog");
  const previousFocus = document.activeElement;
  const options = {
    ...defaultImageOptions,
    fields:
      kind === "fft" ? ["window", "resolution", "fundamental"] : [...defaultImageOptions.fields],
  };
  const composer = createComposer();
  const read = () => host.capturePlot(kind, trackName);
  const capturedAt = () => new Date();
  let photo;
  let still;
  let photoRequest = 0;
  let version = 0;
  let previewUrl;
  let previewTimer;
  let recording;
  let recordingAbort;
  let logo;
  let closing = false;
  let sending = false;
  let loadingPhoto = false;
  let hasFields = false;
  let fieldSignature = "";

  dialog.className = "haltd-image-export";
  dialog.setAttribute("aria-labelledby", "haltd-image-export-title");
  dialog.innerHTML =
    '<header><h2 id="haltd-image-export-title">' +
    l("Export image", "导出图片") +
    '</h2><button type="button" data-action="close">' +
    l("Close", "关闭") +
    "</button></header>" +
    '<div class="haltd-image-layout"><section class="haltd-image-view" aria-label="' +
    l("Export preview", "导出预览") +
    '"><div class="haltd-image-toolbar"><span data-size></span><button type="button" data-action="zoom" aria-pressed="false">' +
    l("Actual size", "实际大小") +
    '</button><button type="button" data-action="refresh">' +
    l("Refresh preview", "刷新预览") +
    '</button></div><div class="haltd-image-stage"><img alt="' +
    l("Preview of the composed chart", "合成后的图表预览") +
    '" hidden /><p data-empty></p></div></section>' +
    '<form class="haltd-image-settings">' +
    control("format", l("Format", "格式"), [
      ["png", "PNG"],
      ["gif", "GIF"],
    ]) +
    control("profile", l("Style", "图表样式"), [
      ["paper", l("Paper", "论文")],
      ["current", l("Current view", "当前视图")],
    ]) +
    control("size", l("PNG width", "PNG 宽度"), [
      ["1600", "1600 px"],
      ["2400", "2400 px"],
    ]) +
    control("ratio", l("Aspect ratio", "比例"), [
      ["original", l("Original", "原比例")],
      ["16:9", "16:9"],
      ["4:5", "4:5"],
    ]) +
    control("duration", l("Recording length", "录制时长"), [
      ["3", l("3 seconds", "3 秒")],
      ["5", l("5 seconds", "5 秒")],
    ]) +
    (kind === "fft"
      ? ""
      : '<label class="haltd-image-check"><input type="checkbox" name="marks" checked>' +
        l("Show measurement markers", "显示测量标记") +
        "</label>") +
    control("watermark", l("Watermark", "水印"), [
      ["off", l("Off", "关闭")],
      ["brand", l("Haltd only", "仅 Haltd")],
      ["info", l("Experiment info", "实验信息")],
    ]) +
    control("footer", l("Watermark style", "水印样式"), [
      ["auto", l("Match figure", "随图表")],
      ["light", l("White", "白底")],
      ["dark", l("Graphite", "石墨")],
      ["theme", l("Theme", "主题色")],
      ["photo", l("Photo footer", "照片铺满底栏")],
      ["letters", l("Photo-filled text", "照片填字")],
    ]) +
    "<label data-photo>" +
    l("Footer photo", "水印照片") +
    '<input type="file" name="photo" accept="image/png,image/jpeg"></label>' +
    '<label class="haltd-image-check" data-photo-plot><input type="checkbox" name="photoInPlot">' +
    l("Use the same photo behind the chart", "用同一张照片做图表背景") +
    "</label>" +
    "<label data-position>" +
    l("Photo position", "照片取景位置") +
    '<input type="range" name="position" min="0" max="100" value="50"></label>' +
    "<label data-title>" +
    l("Title", "标题") +
    '<input type="text" name="title" maxlength="120"></label>' +
    "<fieldset data-fields><legend>" +
    l("Supplementary information", "补充信息") +
    "</legend><div></div></fieldset>" +
    '</form></div><footer><span role="status" data-status></span><button type="button" class="haltd-image-primary" data-action="record">' +
    l("Record GIF", "录制 GIF") +
    '</button><button type="button" data-action="stop">' +
    l("Stop recording", "停止录制") +
    '</button><button type="button" data-action="cancel">' +
    l("Cancel recording", "取消录制") +
    '</button><button type="button" class="haltd-image-primary" data-action="save"></button></footer>';

  const form = dialog.querySelector("form");
  const find = (selector) => dialog.querySelector(selector);
  const action = (name) => find('[data-action="' + name + '"]');
  const fieldList = find("[data-fields] div");
  const image = find("img");
  const empty = find("[data-empty]");
  const status = find("[data-status]");
  const mark = (name) => form.elements.namedItem(name);
  const write = (text) => {
    status.textContent = text;
  };

  function setPreview(blob, width, height, format) {
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = blob ? URL.createObjectURL(blob) : undefined;
    still = blob ? { blob, width, height, format } : undefined;
    image.hidden = !previewUrl;
    empty.hidden = Boolean(previewUrl);
    if (previewUrl) {
      image.src = previewUrl;
      find("[data-size]").textContent = width + " × " + height + " px";
    } else {
      image.removeAttribute("src");
      find("[data-size]").textContent = "";
    }
    controls();
  }

  function controls() {
    const gif = options.format === "gif";
    const active = Boolean(recordingAbort);
    const footerOn = options.watermark !== "off";
    const photoMode = footerOn && (options.footer === "photo" || options.footer === "letters");
    mark("profile").parentElement.hidden = gif;
    mark("size").parentElement.hidden = gif;
    mark("duration").parentElement.hidden = !gif;
    mark("footer").parentElement.hidden = !footerOn;
    find("[data-title]").hidden = options.watermark === "brand";
    find("[data-fields]").hidden = options.watermark !== "info" || !hasFields;
    find("[data-photo]").hidden = !photoMode;
    find("[data-photo-plot]").hidden = !photoMode;
    find("[data-position]").hidden = !photoMode || !photo;
    action("record").hidden = !gif || active;
    action("record").disabled = !still || loadingPhoto;
    action("stop").hidden = !active;
    action("stop").disabled = !recording;
    action("cancel").hidden = !active;
    action("save").hidden = active || (gif && still?.format !== "gif");
    action("save").disabled =
      sending || loadingPhoto || !still || still.blob.size > MAX_IMAGE_BYTES;
    action("save").textContent = gif ? l("Save GIF", "保存 GIF") : l("Save PNG", "保存 PNG");
    action("zoom").disabled = !still;
  }

  function fieldChoices(frame) {
    const items = [...frame.fields, { id: "date", label: l("Export time", "导出时间") }].filter(
      (field) => options.format !== "gif" || !field.moving,
    );
    hasFields = items.length > 0;
    const signature = JSON.stringify(items.map(({ id, label }) => [id, label]));
    if (fieldSignature !== signature) {
      fieldSignature = signature;
      fieldList.replaceChildren(
        ...items.map((field) => {
          const label = document.createElement("label");
          const check = document.createElement("input");
          label.className = "haltd-image-check";
          check.type = "checkbox";
          check.name = "fields";
          check.value = field.id;
          label.append(check, field.label);
          return label;
        }),
      );
    }
    const checks = fieldList.querySelectorAll("input");
    for (const check of checks) check.checked = options.fields.includes(check.value);
  }

  function readSettings() {
    options.format = mark("format").value;
    options.paper = mark("profile").value === "paper";
    options.width = Number(mark("size").value);
    options.ratio = mark("ratio").value;
    options.marks = mark("marks")?.checked ?? false;
    options.watermark = mark("watermark").value;
    options.footer = mark("footer").value;
    options.title = mark("title").value;
    options.photoPosition = Number(mark("position").value) / 100;
    options.photoInPlot = mark("photoInPlot").checked;
    options.fields = [...fieldList.querySelectorAll("input:checked")].map((input) => input.value);
  }

  function readyPhoto() {
    const required = options.watermark !== "off" && ["photo", "letters"].includes(options.footer);
    return !required || Boolean(photo);
  }

  function paintSettingsPreview() {
    clearTimeout(previewTimer);
    const id = ++version;
    setPreview(null);
    controls();
    empty.textContent = l("Preparing preview…", "正在准备预览…");
    const prepare = async (attempt = 0) => {
      try {
        if (options.watermark !== "off" && !logo) logo = await loadImageLogo();
        if (id !== version || closing) return;
        const frame = read();
        if (!frame && attempt < 12) {
          previewTimer = setTimeout(() => void prepare(attempt + 1), 85);
          return;
        }
        if (!frame)
          throw new Error(
            l(
              "No current chart to export. Display a waveform or spectrum and refresh the preview.",
              "暂无可导出的图表。显示波形或频谱后，请刷新预览。",
            ),
          );
        fieldChoices(frame);
        controls();
        if (!readyPhoto())
          throw new Error(
            l("Choose a JPEG or PNG for this watermark.", "请为水印选择一张 JPEG 或 PNG。"),
          );
        const prepared = capturedAt();
        const draw = composer(
          frameForCapture(frame, options.format === "gif"),
          { ...options, photo },
          logo,
          options.format === "gif",
          prepared,
        );
        const { width, height } = draw;
        const blob = await canvasPng(draw);
        if (id !== version || closing) return;
        setPreview(blob, width, height, "png");
        write(
          options.format === "gif"
            ? l("Layout preview · record to preview playback", "版式预览 · 录制后可预览播放")
            : blob.size > MAX_IMAGE_BYTES
              ? l(
                  "Image exceeds 8 MiB. Choose a smaller width.",
                  "图片超过 8 MiB，请选择较小的宽度。",
                )
              : "",
        );
      } catch (error) {
        if (id === version && !closing) {
          empty.textContent = message(error);
          write("");
        }
      }
    };
    previewTimer = setTimeout(() => void prepare(), 55);
  }

  function frameForCapture(frame, gif) {
    if (!gif) return frame;
    const slots = kind === "fft" ? 5 : 1;
    return { ...frame, notes: Array.from({ length: slots }, (_, i) => frame.notes[i] ?? "") };
  }

  async function start() {
    if (recordingAbort || !still || !readyPhoto()) return;
    const abort = new AbortController();
    recordingAbort = abort;
    dialog.dataset.recording = "true";
    controls();
    write(l("Starting GIF…", "正在启动 GIF 录制…"));
    const prepared = capturedAt();
    const duration = Math.min(durationLimit, Number(mark("duration").value) * 1000);
    const selected = { ...options, photo };
    try {
      const { recordGif } = await import(asset("./record.mjs"));
      if (abort.signal.aborted) return;
      const initial = read();
      if (!initial) throw new Error(l("The chart is no longer available.", "当前图表已关闭。"));
      const composeRecording = createComposer();
      recording = recordGif(
        () => {
          const frame = read();
          if (!frame || frame.key !== initial.key || frame.theme !== initial.theme) {
            throw new Error(
              l(
                "Chart source or layout changed during recording.",
                "录制期间图表来源或布局已变化。",
              ),
            );
          }
          return composeRecording(frameForCapture(frame, true), selected, logo, true, prepared);
        },
        duration,
        abort.signal,
        (ms) => {
          write(
            ms
              ? l("Recording GIF", "正在录制 GIF") + " · " + (ms / 1000).toFixed(1) + " s"
              : l("Finishing GIF…", "正在完成 GIF…"),
          );
        },
      );
      controls();
      const result = await recording.result;
      if (closing || abort.signal.aborted) return;
      setPreview(result.blob, result.width, result.height, "gif");
      write(l("Preview playback before saving", "保存前可预览播放效果"));
    } catch (error) {
      if (!closing && !abort.signal.aborted) write(message(error));
    } finally {
      if (recordingAbort === abort) {
        recordingAbort = undefined;
        recording = undefined;
        delete dialog.dataset.recording;
        if (!closing) controls();
      }
    }
  }

  async function save() {
    if (!still || sending || still.blob.size > MAX_IMAGE_BYTES || still.format !== options.format)
      return;
    const { blob, format } = still;
    sending = true;
    controls();
    try {
      const title =
        (options.title || trackName || kind)
          .trim()
          .replace(/[^-\p{L}\p{N}_.]+/gu, "-")
          .slice(0, 80) || "haltd";
      const timestamp = new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-");
      const result = await host.saveImage(blob, title + "-" + timestamp + "." + format);
      if (!closing)
        write(
          result.cancelled
            ? l("Save cancelled", "已取消保存")
            : result.message || l("Saved", "已保存"),
        );
    } catch (error) {
      if (!closing) write(message(error));
    } finally {
      sending = false;
      if (!closing) controls();
    }
  }

  function cancelRecording(text) {
    recordingAbort?.abort(new DOMException("Recording cancelled", "AbortError"));
    if (recordingAbort) {
      recordingAbort = undefined;
      recording = undefined;
      delete dialog.dataset.recording;
      controls();
      write(text);
    }
  }

  function close() {
    if (closing) return;
    closing = true;
    version++;
    photoRequest++;
    clearTimeout(previewTimer);
    cancelRecording("");
    photo?.close();
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    document.removeEventListener("visibilitychange", visibilityChanged);
    document.removeEventListener("keydown", onKey);
    dialog.close();
    dialog.remove();
    if (previousFocus instanceof HTMLElement && previousFocus.isConnected) previousFocus.focus();
  }

  const visibilityChanged = () => {
    if (document.hidden)
      cancelRecording(
        l("Recording cancelled because the workbench became hidden.", "工作台已隐藏，录制已取消。"),
      );
  };
  const onKey = (event) => {
    if (event.key !== "Escape" || event.defaultPrevented) return;
    if (recordingAbort || dialog.contains(document.activeElement)) {
      event.preventDefault();
      if (recordingAbort) cancelRecording(l("Recording cancelled", "已取消录制"));
      else close();
    }
  };

  form.addEventListener("input", async (event) => {
    if (event.target === mark("photo")) {
      const requested = mark("photo").files?.[0];
      if (!requested) return;
      const id = ++photoRequest;
      loadingPhoto = true;
      controls();
      try {
        const bitmap = await loadPhoto(requested);
        if (closing || id !== photoRequest) {
          bitmap.close();
          return;
        }
        photo?.close();
        photo = bitmap;
      } catch (error) {
        if (!closing && id === photoRequest) write(message(error));
        return;
      } finally {
        if (!closing && id === photoRequest) {
          loadingPhoto = false;
          controls();
        }
      }
    }
    if (!closing && !recordingAbort) {
      readSettings();
      paintSettingsPreview();
    }
  });
  form.addEventListener("submit", (event) => event.preventDefault());
  dialog.addEventListener("click", (event) => {
    const name = event.target.closest("button")?.dataset.action;
    if (name === "close") close();
    if (name === "refresh") paintSettingsPreview();
    if (name === "save") void save();
    if (name === "record") void start();
    if (name === "stop") recording?.stop();
    if (name === "cancel") cancelRecording(l("Recording cancelled", "已取消录制"));
    if (name === "zoom") {
      const pressed = dialog.toggleAttribute("data-actual-size");
      action("zoom").setAttribute("aria-pressed", String(pressed));
    }
  });
  document.addEventListener("visibilitychange", visibilityChanged);
  document.addEventListener("keydown", onKey);
  document.body.append(dialog);
  dialog.show();
  paintSettingsPreview();
  return close;
}
