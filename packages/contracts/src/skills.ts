import * as Schema from "effect/Schema";

import { ChatAttachmentId } from "./chatAttachment.ts";
import { ProviderInstanceId } from "./providerInstance.ts";

/**
 * Skills on one machine: the bundled ones Noli ships, the custom ones the user installed, and the
 * ones a harness finds on its own (plugins, project folders). Custom skills live once in the
 * server's state directory and are copied into every harness home. Installed skills never travel
 * between machines; only `disabledSkills` can be fleet-wide.
 */

/** A custom or bundled skill's folder name, which harnesses and `disabledSkills` also use. */
export const SkillName = Schema.String.check(
  Schema.isPattern(/^[-a-zA-Z0-9_.]+$/u),
  Schema.isMaxLength(128),
);
export type SkillName = typeof SkillName.Type;

const ListedName = Schema.String.check(Schema.isMaxLength(256));
const Message = Schema.String.check(Schema.isMaxLength(512));
const Timestamp = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0));
const OperationId = Schema.String.check(Schema.isMaxLength(64));

export const SkillSource = Schema.Literals(["bundled", "custom", "provider"]);
export type SkillSource = typeof SkillSource.Type;

export const SkillEntry = Schema.Struct({
  /** A provider-found skill keeps the harness's own name, which may not be a `SkillName`. */
  name: ListedName,
  description: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(1024))),
  source: SkillSource,
  /** The provider instances whose agents can load it. */
  providers: Schema.Array(ProviderInstanceId),
  /** False when this machine's effective `disabledSkills` names it. */
  enabled: Schema.Boolean,
  /** Only custom skills can be deleted; bundled ones can only be turned off. */
  removable: Schema.Boolean,
});
export type SkillEntry = typeof SkillEntry.Type;

export const SkillOperation = Schema.Struct({
  id: OperationId,
  kind: Schema.Literals(["install", "remove"]),
  /** Known at once for a removal; an install learns it from the skill's `SKILL.md`. */
  name: Schema.NullOr(ListedName),
  /** A restart turns `pending` and `running` into `failed`; nothing is replayed. */
  state: Schema.Literals(["pending", "running", "succeeded", "failed"]),
  message: Schema.NullOr(Message),
  startedAt: Timestamp,
  finishedAt: Schema.NullOr(Timestamp),
});
export type SkillOperation = typeof SkillOperation.Type;

export const SkillsState = Schema.Struct({
  skills: Schema.Array(SkillEntry),
  /** Recent operations, newest first. */
  operations: Schema.Array(SkillOperation),
});
export type SkillsState = typeof SkillsState.Type;

/** A file sent through the signed attachment upload route: `SKILL.md`, .zip, .tar, .tar.gz, .tgz. */
export const SkillUploadSource = Schema.TaggedStruct("upload", {
  attachmentId: ChatAttachmentId,
  /** The name the user picked; it decides the format when the content does not. */
  fileName: Schema.String.check(Schema.isMaxLength(255)),
});
/** A public http(s) address the server fetches; a folder is packed into a .tar by the client. */
export const SkillLinkSource = Schema.TaggedStruct("link", {
  url: Schema.String.check(Schema.isMaxLength(2048)),
});
export const SkillInstallSource = Schema.Union([SkillUploadSource, SkillLinkSource]);
export type SkillInstallSource = typeof SkillInstallSource.Type;

export const SkillsInstallInput = Schema.Struct({
  source: SkillInstallSource,
  /** The user confirmed they trust the skill: it runs as them inside every harness. */
  trust: Schema.Literal(true),
  /** A repeated id is answered with the operation it already started. */
  operationId: Schema.optionalKey(OperationId),
});
export type SkillsInstallInput = typeof SkillsInstallInput.Type;

export const SkillsRemoveInput = Schema.Struct({
  name: SkillName,
  operationId: Schema.optionalKey(OperationId),
});
export type SkillsRemoveInput = typeof SkillsRemoveInput.Type;

export const SkillsDetailInput = Schema.Struct({ name: ListedName });
export type SkillsDetailInput = typeof SkillsDetailInput.Type;

export const SkillFileEntry = Schema.Struct({
  /** Relative, `/`-separated. */
  path: Schema.String.check(Schema.isMaxLength(1024)),
  size: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
});
export type SkillFileEntry = typeof SkillFileEntry.Type;

export const SkillDetail = Schema.Struct({
  entry: SkillEntry,
  /** `SKILL.md` as written, frontmatter included; null when it is not readable text. */
  document: Schema.NullOr(Schema.String),
  files: Schema.Array(SkillFileEntry),
});
export type SkillDetail = typeof SkillDetail.Type;

export const SkillsFileInput = Schema.Struct({
  name: ListedName,
  path: Schema.String.check(Schema.isMaxLength(1024)),
});
export type SkillsFileInput = typeof SkillsFileInput.Type;

export const SkillFile = Schema.Struct({
  path: Schema.String.check(Schema.isMaxLength(1024)),
  size: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
  /** Null for binary files and for text over 1 MiB. */
  text: Schema.NullOr(Schema.String),
});
export type SkillFile = typeof SkillFile.Type;

export class SkillsError extends Schema.TaggedError<SkillsError>()("SkillsError", {
  code: Schema.Literals([
    /** The name belongs to a bundled skill: it cannot be installed over or deleted. */
    "bundled",
    "not_found",
    /** Too many operations are waiting; one must finish first. */
    "busy",
    /** The uploaded file expired or was never stored. */
    "upload_missing",
  ]),
  skill: Schema.optionalKey(ListedName),
}) {
  override get message(): string {
    switch (this.code) {
      case "bundled":
        return `${this.skill ?? "This skill"} comes with Noli. It can be turned off but not replaced or deleted.`;
      case "not_found":
        return `${this.skill ?? "The skill"} is not installed on this machine.`;
      case "busy":
        return "Too many skill changes are waiting. Try again when one finishes.";
      case "upload_missing":
        return "The uploaded file is no longer available. Choose it again.";
    }
  }
}
