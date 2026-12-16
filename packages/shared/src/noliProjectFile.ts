import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import { NoliProjectFile, NOLI_PROJECT_FILE_SCHEMA_URL } from "@noli/contracts";

import { fromLenientJson } from "./schemaJson.ts";

export const NoliProjectFileFromJson = fromLenientJson(NoliProjectFile);

const decodeNoliProjectFile = Schema.decodeExit(NoliProjectFileFromJson);

export function parseNoliProjectFile(contents: string): NoliProjectFile | null {
  const decoded = decodeNoliProjectFile(contents);
  return Exit.isSuccess(decoded) ? decoded.value : null;
}

export function buildNoliProjectFileJsonSchema(): Record<string, unknown> {
  const document = Schema.toJsonSchemaDocument(NoliProjectFile, { onExcessProperty: "error" });
  const jsonSchema: Record<string, unknown> = {
    $schema: "https://json-schema.org/draft/2020-12/schema",
    $id: NOLI_PROJECT_FILE_SCHEMA_URL,
    ...document.schema,
  };
  if (document.definitions && Object.keys(document.definitions).length > 0) {
    jsonSchema.$defs = document.definitions;
  }
  return jsonSchema;
}
