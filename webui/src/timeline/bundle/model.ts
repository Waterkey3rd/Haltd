import type { Client } from "../../client";

export interface RedactionEntryDto {
  field: string;
  originalPreview: string;
  redactedValue: string;
  reason: string;
}

export interface RedactionReportDto {
  entries: RedactionEntryDto[];
}

export interface MissingResourceDto {
  kind: string;
  detail?: string;
}

export type CompatReadabilityDto =
  | { class: "fullRecomputable" }
  | {
      class: "partiallyReadable";
      reasons: string[];
      missingResources: MissingResourceDto[];
      droppedTailBytes: number;
    }
  | {
      class: "unreadable";
      errorKind: string;
      detail: string;
    };

export interface CompatReportDto {
  productVersion: string;
  readerFormatVersion: number;
  artifactKind: "run" | "bundle" | "segment";
  detectedFormatVersion: number | null;
  readability: CompatReadabilityDto;
  totalSamples: number;
  segmentCount: number;
  missingResources: MissingResourceDto[];
  inputUntouched: boolean;
  exitCodeHint: number;
}

export interface BundleManifestDto {
  bundleFormatVersion: number;
  producerVersion: string;
  executesCode: boolean;
  missingResources: MissingResourceDto[];
  redaction: RedactionReportDto;
  files: Array<{ relativePath: string; bytes: number; blake3Hex: string }>;
}

export interface BundleInspectReply {
  manifest: BundleManifestDto | null;
  batchesCount: number | null;
  boundariesCount: number | null;
  rttChunksCount: number | null;
  compat: CompatReportDto;
}

export interface BundleExportParams {
  sourceRunDir: string;
  outputDir: string;
  elfAvailable: boolean;
  stripAbsolutePaths: boolean;
  redactTokens: string[];
}

type Rpc = Pick<Client, "call">;

export function parseTokens(raw: string): string[] {
  return raw
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

export function defaultBundleOutputDir(sourceRunDir: string): string {
  const clean = sourceRunDir.trim().replace(/[\\/]+$/, "");
  return clean ? `${clean}_bundle_v1` : "";
}

export function buildCompatCliCommand(path: string): string {
  const escaped = path.replace(/'/g, "'\\''");
  return `haltd compat inspect '${escaped}'`;
}

export function formatMissingResource(res: MissingResourceDto, zh: boolean): string {
  switch (res.kind) {
    case "missingElf":
      return zh ? "缺 ELF 符号文件 (MissingElf)" : "Missing ELF symbols (MissingElf)";
    case "missingIndex":
      return zh ? "缺索引清单 (MissingIndex)" : "Missing index manifest (MissingIndex)";
    case "missingRtos":
    case "missingRtosSymbols":
      return zh ? "缺 RTOS 符号 (MissingRtos)" : "Missing RTOS symbols (MissingRtos)";
    case "truncatedStorage":
      return res.detail
        ? `${zh ? "存储截尾" : "Truncated storage"}: ${res.detail}`
        : zh
          ? "存储截尾 (TruncatedStorage)"
          : "Truncated storage";
    default:
      return res.detail ? `${res.kind}: ${res.detail}` : res.kind;
  }
}

export function previewBundleRedaction(
  client: Rpc,
  params: Omit<BundleExportParams, "outputDir">,
): Promise<RedactionReportDto> {
  if (!params.sourceRunDir.trim()) {
    return Promise.reject(new Error("sourceRunDir is required"));
  }
  return client.call<RedactionReportDto>("preview.bundle.export", {
    sourceRunDir: params.sourceRunDir.trim(),
    previewOnly: true,
    elfAvailable: params.elfAvailable,
    redaction: {
      stripAbsolutePaths: params.stripAbsolutePaths,
      redactTokens: params.redactTokens,
    },
  });
}

export function exportRedactedBundle(
  client: Rpc,
  params: BundleExportParams,
): Promise<BundleManifestDto> {
  if (!params.sourceRunDir.trim() || !params.outputDir.trim()) {
    return Promise.reject(new Error("sourceRunDir and outputDir are required"));
  }
  return client.call<BundleManifestDto>("preview.bundle.export", {
    sourceRunDir: params.sourceRunDir.trim(),
    outputDir: params.outputDir.trim(),
    previewOnly: false,
    elfAvailable: params.elfAvailable,
    redaction: {
      stripAbsolutePaths: params.stripAbsolutePaths,
      redactTokens: params.redactTokens,
    },
  });
}

export function inspectArtifactCompat(client: Rpc, dir: string): Promise<BundleInspectReply> {
  if (!dir.trim()) return Promise.reject(new Error("dir is required"));
  return client.call<BundleInspectReply>("preview.bundle.inspect", { dir: dir.trim() });
}
