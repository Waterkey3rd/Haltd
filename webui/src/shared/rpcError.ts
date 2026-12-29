import type { HaltdDiagnostic } from "../protocol";

function isStringList(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

export function isHaltdDiagnostic(value: unknown): value is HaltdDiagnostic {
  if (!value || typeof value !== "object") return false;
  const obj = value as Partial<HaltdDiagnostic>;
  return (
    typeof obj.id === "number" &&
    Number.isInteger(obj.id) &&
    obj.id >= 0 &&
    obj.id <= 0xffffffff &&
    typeof obj.code === "string" &&
    typeof obj.message === "string" &&
    (obj.detail === undefined || typeof obj.detail === "string") &&
    isStringList(obj.causes) &&
    isStringList(obj.actions)
  );
}

export class BackendRpcError extends Error {
  constructor(
    message: string,
    readonly rpcCode: number,
    readonly haltd?: HaltdDiagnostic,
  ) {
    super(message);
    this.name = "BackendRpcError";
  }

  static from(error: { code?: unknown; message?: unknown; data?: unknown }): BackendRpcError {
    return new BackendRpcError(
      typeof error.message === "string" ? error.message : "RPC error",
      typeof error.code === "number" ? error.code : -32000,
      isHaltdDiagnostic(error.data) ? error.data : undefined,
    );
  }
}
