# Skills management

Skills belong to the execution machine's active Oh My Pi environment. Open **Settings → Skills** and choose the machine at the top of Settings. The **Oh My Pi** section continues to contain Plugins, not Skills.

Native tools use the `omp-noli` bridge's hello protocol 1. Capability audiences are `main-only-v1`, `session-v1` and `native-provenance-v1`; each capability requires its exact label and registration receipt before use.

## Sources and trust

Noli ships nine bundled workflows: `babysit-pr`, `council`, `file-pr`, `full-send`, `full-stop`, `leaving-pr-comments`, `modernize`, `review-loop`, and `takeover`. Bundled skills are Noli-managed content: enable or disable them, but do not delete or edit their managed copies. Updates replace bundled content without clearing the user's disabled-skill choices. A custom skill with a conflicting name is not overwritten; Skills reports the conflicting names and leaves those bundled copies uninstalled. Any custom folder containing a `SKILL.md` claims its folder name, even when that file is unreadable or its frontmatter is invalid.

Bundled preparation runs before each managed OMP launch and is best effort: an invalid native config or filesystem error logs a rate-limited warning and keeps the previously published bundled generation, and the launch proceeds. If OMP or another writer changes the native config while Noli prepares it, Noli re-reads and recomputes rather than overwriting the change. Each launch marks the generation it publishes as in use (at most once a day). A previous generation stays for seven days after its last launch, so sessions started before one or more switches keep reading their skill files; older generations are deleted.

A managed OMP or bridge update copies each profile, native config included, into a new state generation, so the copied config still names the bundled directories of earlier generations. Preparation recognizes this profile's bundled directories in any generation as Noli's own: it never scans them as custom skills or reports their skills as conflicts, and replaces every such reference with the new generation's. Profiles that earlier updates left with stale references, and with every bundled skill reported as a conflict, recover on their next launch. Genuine custom directories, same-name custom skills, disabled-skill choices and unrelated native settings are kept.

OMP lists each skill in its system prompt under a short routing hint, and the first time it sees a skill description it asks the `smol` model to write that hint. Bundled skills never cost that request: preparation also stores Noli's own hint for each bundled skill in the profile's OMP skill-description cache, keyed exactly as OMP keys it, and never replaces a hint already there. Custom, registry and auto-learn skills keep OMP's behavior: one `smol` request per new description, cached afterwards. If seeding fails, Noli logs a rate-limited warning and OMP asks its model for the missing hints once.

Custom skills are installed or placed on the selected machine. Registry and auto-learn entries retain their source labels. Skills may contain executable scripts; inspect their instructions and files before enabling them. Installing or enabling a skill authorizes its use in new OMP sessions; it does not rewrite an already-running session's prompt.

## Installing

Install from a single `SKILL.md`, a browser-selected directory, a `.zip`, `.tar`, `.tar.gz`, or `.tgz`, or a direct HTTP(S) URL to a skill file or archive. Directory uploads preserve relative file paths. Uploads transfer bytes to the selected execution machine; a URL is downloaded by that machine, not by the browser. Existing custom destinations are never overwritten.

An archive must contain exactly one skill root, either at its top level or under one containing directory. A skill is named by its `SKILL.md` frontmatter `name`, else by its containing directory; a lone `SKILL.md` or an archive with `SKILL.md` at its root must declare `name`. macOS Finder metadata (`__MACOSX/` and `.DS_Store`) and the pax global header written by `git archive` (and forge tarball downloads) are skipped. Absolute paths, parent traversal, links, devices, encrypted ZIP entries, and unsafe or oversized archives are rejected. Installation is bounded to depth 24, 10,000 entries, 16 MiB per file and 64 MiB total expanded content, with an additional expansion-ratio limit. Upload stages accept at most eight concurrent transfers, use SHA-256 for each chunk and the complete archive, and are reclaimed after one hour of inactivity when a new transfer starts. Transfers allow bounded TAR header/padding overhead in addition to the expanded-content limit.

URL installation accepts HTTP(S) only, bounds response size and duration, and validates every redirect and resolved destination. Loopback, private, link-local, unspecified, multicast and other special-use destinations (for example IPv4 192.0.0.0/24 and 192.0.2.0/24; IPv6 Teredo 2001::/32, benchmarking 2001:2::/48, ORCHID 2001:10::/28 and 2001:20::/28, and documentation 2001:db8::/32) are refused; the rest of the global IPv6 space, including 2001::/16 outside those ranges, is allowed. A local HTTP development server therefore is not a supported production install source; upload the same file instead.

A downloaded file's type comes from its content (ZIP, gzip and tar signatures). A `SKILL.md`, which has none, is recognised from the response's `Content-Disposition` filename or from the first URL in the redirect chain that names a supported file. Forge archive links that redirect to extensionless download URLs therefore install.

## Accepted operations

Install, enable, disable and delete acknowledge a durable operation identity before doing DNS, downloading, extracting, changing files or starting the native SDK. Skills shows accepted/applying operations and their errors, keeps toggles and deletes optimistic, and reconciles the actual installed state when an operation finishes. Switching machine, closing Settings or hiding the window stops the visible status poll, not the server operation. Polling reads the bounded operation projection; it does not repeatedly run SDK discovery.

Skills reuses the native-settings store's single writer, durable publication and accept-then-materialize lifecycle. Its ordered effect reservation is not a mutex held across network or SDK work. Up to eight operations per environment may be pending; repeated identical pending intent returns the same identity. Completed state is bounded to 128 records and retained for up to seven days, pruned on the next acceptance. After a server restart, interrupted operations become visible failures rather than replaying a potentially completed filesystem promotion. Inspect the installed state before retrying an interrupted operation.

## Viewing and removing

Skills are grouped by source (Bundled, Custom, Registry, Auto-learned). Each row has an enabled switch and a menu with **View** and, when the machine allows it, **Delete…**, which asks for confirmation. **Install skill** opens one dialog for a file, a folder or a link, and follows the install to its result. A failed change reverts its row and shows the machine's reason beside it, with Retry and Dismiss. **View** opens a side panel with the skill's metadata, its rendered `SKILL.md` and the bounded file list; select a file to read it. Text-file viewing does not follow symbolic links. Large text uses the application's chunked plain-text renderer rather than parsing or highlighting an unbounded document.

Disable a skill to keep its files but stop OMP discovering it as enabled. Re-enable it to restore availability in new sessions. Delete removes a custom or auto-learn skill directory, or uninstalls a registry package, on the selected machine. Bundled entries have no delete action and the server refuses their deletion independently of the UI. A request to delete a bundled skill is rejected before any operation is accepted, with "Bundled skills can be disabled but not deleted"; the background executor repeats that check before touching files.

## Remote authorization

Every operation targets the selected machine. Remote management requires an authenticated controller relationship accepted by that machine, not merely a discovered peer or fleet-sync membership. The server enforces this authority; hiding or showing client controls is not an authorization boundary. Other native settings consent and secret-write restrictions are unchanged.
