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
  | { class: "unreadable"; errorKind: string; detail: string };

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

export const parseTokens = (raw: string): string[] =>
  raw
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);

export const defaultBundleOutputDir = (sourceRunDir: string): string => {
  const clean = sourceRunDir.trim().replace(/[\\/]+$/, "");
  return clean ? `${clean}_bundle_v1` : "";
};

export const buildCompatCliCommand = (path: string): string =>
  `haltd compat inspect '${path.replace(/'/g, "'\\''")}'`;

const MISSING_LABELS: Record<string, [string, string]> = {
  missingElf: ["Missing ELF symbols (MissingElf)", "缺 ELF 符号文件 (MissingElf)"],
  missingIndex: ["Missing index manifest (MissingIndex)", "缺索引清单 (MissingIndex)"],
  missingRtos: ["Missing RTOS symbols (MissingRtos)", "缺 RTOS 符号 (MissingRtos)"],
  missingRtosSymbols: ["Missing RTOS symbols (MissingRtos)", "缺 RTOS 符号 (MissingRtos)"],
};

export function formatMissingResource(res: MissingResourceDto, zh: boolean): string {
  if (res.kind in MISSING_LABELS) return MISSING_LABELS[res.kind][zh ? 1 : 0];
  if (res.kind === "truncatedStorage") {
    return res.detail
      ? `${zh ? "存储截尾" : "Truncated storage"}: ${res.detail}`
      : zh
        ? "存储截尾 (TruncatedStorage)"
        : "Truncated storage";
  }
  return res.detail ? `${res.kind}: ${res.detail}` : res.kind;
}

function callBundleExport<T>(
  client: Rpc,
  params: Omit<BundleExportParams, "outputDir"> & { outputDir?: string },
  previewOnly: boolean,
): Promise<T> {
  if (!params.sourceRunDir.trim() || (!previewOnly && !params.outputDir?.trim())) {
    return Promise.reject(
      new Error(
        previewOnly ? "sourceRunDir is required" : "sourceRunDir and outputDir are required",
      ),
    );
  }
  return client.call<T>("bundle.export", {
    sourceRunDir: params.sourceRunDir.trim(),
    ...(previewOnly ? {} : { outputDir: params.outputDir?.trim() }),
    previewOnly,
    elfAvailable: params.elfAvailable,
    redaction: {
      stripAbsolutePaths: params.stripAbsolutePaths,
      redactTokens: params.redactTokens,
    },
  });
}

export const previewBundleRedaction = (
  client: Rpc,
  params: Omit<BundleExportParams, "outputDir">,
): Promise<RedactionReportDto> => callBundleExport(client, params, true);

export const exportRedactedBundle = (
  client: Rpc,
  params: BundleExportParams,
): Promise<BundleManifestDto> => callBundleExport(client, params, false);

export function inspectArtifactCompat(client: Rpc, dir: string): Promise<BundleInspectReply> {
  if (!dir.trim()) return Promise.reject(new Error("dir is required"));
  return client.call<BundleInspectReply>("bundle.inspect", { dir: dir.trim() });
}
