/**
 * Turns a downloaded or uploaded file into one skill folder: picks the format, unpacks it under
 * the skill limits and checks its shape. Exactly one `SKILL.md`, either at the archive root
 * (then its frontmatter must name the skill) or directly inside the archive's one top folder.
 */
import {
  extractUpdateArchive,
  extractUpdateZip,
  isUpdateArchiveError,
  type StrictArchiveLimits,
} from "@noli/shared/updateArchive";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { parse as parseYamlDocument } from "yaml";

import { quoteColonPlainScalars } from "../provider/Drivers/skillFrontmatter.ts";

export const SKILL_ARCHIVE_LIMITS: StrictArchiveLimits = {
  entries: 10_000,
  fileBytes: 16 * 1024 * 1024,
  totalBytes: 64 * 1024 * 1024,
  depth: 24,
  expansionRatio: 200,
  portablePaths: true,
};

/** The largest download or upload a skill may come from. */
export const SKILL_SOURCE_MAX_BYTES = SKILL_ARCHIVE_LIMITS.totalBytes;

export const SKILL_NAME_PATTERN = /^[-a-zA-Z0-9_.]+$/u;
const SKILL_NAME_MAX_LENGTH = 128;
export const SKILL_DOCUMENT = "SKILL.md";

export type SkillFormat = "skill-md" | "zip" | "tar" | "tar.gz";

export class SkillPrepareError extends Schema.TaggedError<SkillPrepareError>()(
  "SkillPrepareError",
  { message: Schema.String, cause: Schema.optional(Schema.Defect()) },
) {}

const refuse = (message: string) => new SkillPrepareError({ message });

const FRONTMATTER_PATTERN = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/u;

/** `name` and `description` from a `SKILL.md`'s frontmatter, where present and plain strings. */
export function skillFrontmatter(contents: string): {
  readonly name?: string;
  readonly description?: string;
} {
  const match = FRONTMATTER_PATTERN.exec(contents);
  if (match === null) return {};
  const source = match[1] ?? "";
  let parsed: unknown;
  try {
    parsed = parseYamlDocument(source);
  } catch {
    try {
      parsed = parseYamlDocument(quoteColonPlainScalars(source));
    } catch {
      return {};
    }
  }
  if (typeof parsed !== "object" || parsed === null) return {};
  const record = parsed as Record<string, unknown>;
  const name = typeof record.name === "string" ? record.name.trim() : "";
  const description = typeof record.description === "string" ? record.description.trim() : "";
  return {
    ...(name === "" ? {} : { name }),
    ...(description === "" ? {} : { description }),
  };
}

export const isSkillName = (name: string) =>
  name.length <= SKILL_NAME_MAX_LENGTH && SKILL_NAME_PATTERN.test(name) && !/^\.+$/u.test(name);

/** The file name a `Content-Disposition` header gives, if any. */
export function dispositionFileName(header: string | null | undefined): string | null {
  if (header === null || header === undefined) return null;
  const extended = /filename\*\s*=\s*(?:[\w-]+)?'[^']*'([^;]+)/iu.exec(header);
  if (extended?.[1] !== undefined) {
    try {
      return decodeURIComponent(extended[1].trim());
    } catch {
      return null;
    }
  }
  const plain = /filename\s*=\s*(?:"([^"]*)"|([^;]+))/iu.exec(header);
  return (plain?.[1] ?? plain?.[2])?.trim() ?? null;
}

const formatOfName = (name: string): SkillFormat | null => {
  const lowered = name.toLowerCase();
  if (lowered.endsWith(".zip")) return "zip";
  if (lowered.endsWith(".tar.gz") || lowered.endsWith(".tgz")) return "tar.gz";
  if (lowered.endsWith(".tar")) return "tar";
  if (lowered.endsWith(".md")) return "skill-md";
  return null;
};

/** A URL's last path segment, which is what names a file in a redirect chain. */
const urlFileName = (url: string) => {
  const parsed = URL.parse(url);
  return parsed === null ? url : (parsed.pathname.split("/").at(-1) ?? "");
};

/**
 * The content signature first (zip, gzip, ustar), then the `Content-Disposition` name, then the
 * first of `names` that names a supported file.
 */
export function detectSkillFormat(
  head: Uint8Array,
  hints: { readonly contentDisposition?: string | null; readonly names: ReadonlyArray<string> },
): SkillFormat | null {
  if (head[0] === 0x50 && head[1] === 0x4b && (head[2] === 0x03 || head[2] === 0x05)) return "zip";
  if (head[0] === 0x1f && head[1] === 0x8b) return "tar.gz";
  if (head.length >= 262 && Buffer.from(head.subarray(257, 262)).toString("latin1") === "ustar") {
    return "tar";
  }
  const disposition = dispositionFileName(hints.contentDisposition);
  const fromDisposition = disposition === null ? null : formatOfName(disposition);
  if (fromDisposition !== null) return fromDisposition;
  for (const name of hints.names) {
    const format = formatOfName(urlFileName(name));
    if (format !== null) return format;
  }
  return null;
}

const ARCHIVE_REFUSALS: Record<string, string> = {
  absolute_path: "The archive contains an absolute path.",
  parent_path: "The archive contains a path that leaves its folder.",
  bad_path: "The archive contains a path with a backslash, colon or control character.",
  link: "The archive contains a link. Skills may only contain files and folders.",
  link_write: "The archive contains a link. Skills may only contain files and folders.",
  unsupported_entry:
    "The archive contains an entry that is not a plain file or folder, or is encrypted.",
  duplicate_entry: "The archive contains the same path twice.",
  entry_limit: "The archive has more than 10,000 entries.",
  file_limit: "A file in the archive is larger than 16 MiB.",
  total_limit: "The archive unpacks to more than 64 MiB.",
  depth_limit: "The archive nests folders more than 24 levels deep.",
  ratio_limit: "The archive expands too much for its size.",
  empty: "The archive is empty.",
  replaces_file: "The archive contains a file and a folder with the same path.",
};

const archiveRefusal = (cause: unknown) =>
  new SkillPrepareError({
    message: isUpdateArchiveError(cause)
      ? (ARCHIVE_REFUSALS[cause.code] ?? "The archive is damaged or not a supported format.")
      : "The archive could not be unpacked.",
    cause,
  });

const readHead = Effect.fn("SkillPrepare.readHead")(function* (file: string) {
  const fs = yield* FileSystem.FileSystem;
  return yield* Effect.scoped(
    Effect.gen(function* () {
      const handle = yield* fs.open(file, { flag: "r" });
      const head = yield* handle.readAlloc(512);
      return head._tag === "Some" ? head.value : new Uint8Array();
    }),
  );
});

export interface PreparedSkill {
  readonly name: string;
  readonly description?: string;
  /** The finished skill folder inside the work directory, ready to be renamed into the store. */
  readonly directory: string;
}

/**
 * Prepares `file` in the empty folder `workDirectory`. `names` are the upload's file name or the
 * link's redirect chain, in order.
 */
export const prepareSkill = Effect.fn("SkillPrepare.prepare")(function* (input: {
  readonly file: string;
  readonly names: ReadonlyArray<string>;
  readonly contentDisposition?: string | null;
  readonly workDirectory: string;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const ioError = (cause: unknown) =>
    new SkillPrepareError({ message: "The skill could not be read.", cause });
  const info = yield* fs.stat(input.file).pipe(Effect.mapError(ioError));
  if (Number(info.size) > SKILL_SOURCE_MAX_BYTES) {
    return yield* refuse("The file is larger than 64 MiB.");
  }
  const head = yield* readHead(input.file).pipe(Effect.mapError(ioError));
  const format = detectSkillFormat(head, {
    contentDisposition: input.contentDisposition ?? null,
    names: input.names,
  });
  if (format === null) {
    return yield* refuse("Choose a SKILL.md, .zip, .tar, .tar.gz or .tgz file.");
  }

  const unpacked = path.join(input.workDirectory, "unpacked");
  yield* fs.makeDirectory(unpacked, { mode: 0o700 }).pipe(Effect.mapError(ioError));
  if (format === "skill-md") {
    if (Number(info.size) > SKILL_ARCHIVE_LIMITS.fileBytes) {
      return yield* refuse("SKILL.md is larger than 16 MiB.");
    }
    yield* fs
      .copyFile(input.file, path.join(unpacked, SKILL_DOCUMENT))
      .pipe(Effect.mapError(ioError));
  } else {
    yield* Effect.tryPromise({
      try: () =>
        format === "zip"
          ? extractUpdateZip(input.file, unpacked, null, SKILL_ARCHIVE_LIMITS)
          : extractUpdateArchive(input.file, unpacked, null, {
              ...SKILL_ARCHIVE_LIMITS,
              plainTar: format === "tar",
            }),
      catch: archiveRefusal,
    });
  }

  const entries = yield* fs
    .readDirectory(unpacked, { recursive: true })
    .pipe(Effect.mapError(ioError));
  const documents = entries.filter((entry) => path.basename(entry) === SKILL_DOCUMENT);
  if (documents.length === 0) return yield* refuse("The skill has no SKILL.md.");
  if (documents.length > 1) return yield* refuse("The skill has more than one SKILL.md.");
  const document = documents[0]!;
  const top = yield* fs.readDirectory(unpacked).pipe(Effect.mapError(ioError));
  const atRoot = document === SKILL_DOCUMENT;
  if (!atRoot) {
    const segments = document.split(/[\\/]/u);
    if (segments.length !== 2) {
      return yield* refuse("SKILL.md must sit at the top of the skill's folder.");
    }
    if (top.length !== 1) {
      return yield* refuse("The archive must hold one skill folder and nothing beside it.");
    }
  }
  const directory = atRoot ? unpacked : path.join(unpacked, top[0]!);
  const contents = yield* fs
    .readFileString(path.join(directory, SKILL_DOCUMENT))
    .pipe(Effect.mapError(ioError));
  const frontmatter = skillFrontmatter(contents);
  if (atRoot && frontmatter.name === undefined) {
    return yield* refuse("SKILL.md needs a name in its frontmatter.");
  }
  const name = frontmatter.name ?? top[0]!;
  if (!isSkillName(name)) {
    return yield* refuse(
      "A skill name may only use letters, digits, dots, dashes and underscores, up to 128 characters.",
    );
  }
  return {
    name,
    ...(frontmatter.description === undefined ? {} : { description: frontmatter.description }),
    directory,
  } satisfies PreparedSkill;
});
