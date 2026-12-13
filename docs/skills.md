# Skills

A skill is a folder of instructions, led by a `SKILL.md`, that an agent loads when its task calls for it. Settings → Skills lists the skills on the machine chosen at the top of Settings, in three groups:

- **Bundled** skills come with Noli. You can turn them off, but not delete or replace them.
- **Custom** skills are the ones you installed on this machine.
- **From providers** are skills an agent's own client found, for example in a project's folders or a plugin.

Claude Code, Codex, OpenCode and Antigravity on that machine all see the same bundled and custom skills.

## Review and council

The bundled `review-loop` and `council` skills hand the work to separate agents that run on the models you chose for the review role and the three council seats in Settings → Providers. Start one by typing `$review-loop` or `$council` in a message, or with **Review changes** or **Council review** in the composer's review menu or the command palette. From the composer's menu, text already in the composer goes along as a note.

- Review and council agents only read, on the model of their role. They can look at files and run `git diff`, `git status`, `git log` and `git show`, but cannot edit, commit, push, comment or start other tasks. Antigravity has no shell, so an agent there gets the diff in its task instead. They report back to the thread that started them, which acts on what they found.
- If no review model is set, review uses your main model. If your main model is Auto, choose a review model.
- A council needs all three seats set, each on a different provider. An empty seat is never filled with another model.

## Install a skill

Choose **Install skill**, then one of:

- **File:** a `SKILL.md`, or an archive (`.zip`, `.tar`, `.tar.gz`, `.tgz`) holding one skill folder.
- **Folder:** a skill folder on the computer you are using.
- **Link:** a public `http` or `https` address of a `SKILL.md` or an archive. The machine you install on downloads it itself.

You must confirm that you trust the skill: its instructions and scripts run as you, inside every agent on that machine.

A skill must hold exactly one `SKILL.md`. A `SKILL.md` that is not inside a folder needs a `name` in its frontmatter. Names use letters, digits, `.`, `-` and `_`, and cannot be a bundled skill's name or the name of a skill already installed. Skills over 64 MiB, files over 16 MiB, more than 10,000 files, and links inside the archive are refused. A file sent to another machine through Noli Mesh can be at most 50 MB; use a link for a larger skill. A link must point to a public address; private and local addresses are refused, and at most five redirects are followed.

The install shows on the page while it runs. If it fails, the page says why; a link can be retried, a file must be chosen again.

## Skills and your other machines

Installing a skill puts it on the machine chosen in Settings only. To use it on another machine, choose that machine and install it there.

Turning a skill off can apply to all your paired machines or to this machine only, like other shared settings. A skill turned off on every machine stays off on a machine that installs it later.

## Remove a skill

**Delete…** removes a custom skill from every agent on that machine. Bundled skills can only be turned off.
