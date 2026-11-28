# CI/CD variables and Actions secrets

Native forge tools manage GitLab project, ancestor-group and instance CI/CD variables, plus GitHub Actions repository, environment and organisation variables and secrets. They use the repository's selected Noli account and native transport. Instance variables require that account to be a GitLab instance administrator. Organisation operations are restricted to the selected repository's owning GitHub organisation.

## Read metadata

Use `noli_forge_read_v1` with `resource: "variables"`. `list` takes `scope`, `kind` and `page`; `get` takes `target` and optional `environment_scope`. GitLab duplicate keys require an exact environment scope. Results contain metadata only, including for ordinary unmasked variables whose upstream API returns a value.

GitLab metadata includes the key, protected, masked, hidden and raw flags, environment scope and description. GitHub metadata includes the name, update time and visibility when supplied by GitHub. GitHub repository/environment endpoints do not always report visibility; Noli leaves it unknown rather than inventing organisation-level visibility. Cached offline metadata retains the original account and repository context.

Variable cache reads and writes run on the blocking pool. An online read reports a fresh provider observation, but identical metadata does not rewrite the durable cache row or change its revision and stored timestamps. Offline reads retain the timestamps of the last changed observation.

## Supply a value

1. In Tasks → Releases, choose **Use open task workspace** for the intended live thread.
2. Select the local value file and choose **Use in thread**. This uses the existing private selected-file handover; it does not publish the file or approve a change.
3. The agent reads `resource: "release_files"` and references the handed-over `selection_id` in the variable create or update. It must not read the file into the conversation. The model cannot supply inline content, a local path, a value digest or a different owner.
4. Review the key, scope, kind and flags in the input dock, then approve or deny that exact operation. All variable changes require a human decision, even in Yolo threads. Deletion requires the exact destructive confirmation.

The server limits values to 48 KiB, with GitLab's additional 10,000-character limit, preserves file bytes without trimming, and verifies the immutable selection before dispatch. Revocation, expiry, account/repository changes, a disconnected selecting controller or replacement of the native session invalidates the handover. Selected values are private staging files, not transcript attachments or journal payloads. The journal records only the opaque selection ID and metadata. Approval digests bind that intent, not a plaintext value or a value hash.

## Write intent

The write tool accepts `payload.kind: "variables"` with an `operation` tagged `create`, `update` or `delete`. All operations carry `target: {scope, kind, key}` and `flags`. Create and update also carry `selection_id`. Delete does not accept a value selection. The outer resource target and precondition may be omitted; Noli resolves the selected repository itself.

Scopes are `gitlab_project`, `gitlab_group` with `group_id`, `gitlab_instance`, `github_repository`, `github_environment` with `environment`, and `github_organization` with `organization`. A group must be an ancestor of the selected project's namespace. GitLab `kind: "secret"` means masked or hidden; `kind: "variable"` means neither. Flags are `protected`, `masked`, `hidden`, `raw`, `environment_scope` and nullable `description`. GitLab instance variables do not support hidden state or environment filters. Use `"*"` as their unscoped environment marker. GitHub does not accept GitLab flags: use false for each boolean, `"*"` for environment scope and null for description.

Organisation writes also require `visibility`, one of `all`, `private` or `selected`. `selected_repository_ids` contains at most 100 sorted unique native repository IDs and must be empty for the other visibility modes. Noli verifies that each selected repository belongs to the same organisation. Both access controls appear in the approval. A metadata get fetches the exact selected-repository inventory; list results show visibility without per-variable repository fan-out. Other scopes use null visibility and an empty repository list.

GitHub secrets use a fresh sealed box with the scope's public key. Plaintext reaches only the private native request construction; it never becomes a proposal or approval field. Provider error bodies can echo input, so variable reads and writes return only sanitized error classes and fixed descriptions. An acknowledged write requires the response to the original approved send. A lost response remains unknown: metadata cannot prove the uploaded secret value, and Noli never retries an uncertain change.

## Protocol and independent plugin

The protocol stays at version 1. Noli generates native tool schemas from the additive typed contracts. The separately maintained `omp-noli` plugin must accept the `variables` read resource and write payload, pass them unchanged through the existing authenticated forge host tools, and use the updated schema definitions for `ForgeVariablesRequest`, `ForgeVariableRead`, `ForgeVariableScope`, `ForgeVariableKind`, `ForgeVariableTarget`, `ForgeVariableFlags` and `ForgeVariableWrite`. Its write schema must allow the `variables` precondition and its status schema must accept the `variables` write class and `variable` evidence. It must not add a `value`, path, bytes, digest, credential or approval-answer field. Update plugin guidance to require the existing selected-file handover and human approval even under Yolo. No new host tool, API version, plugin release or Noli plugin pin change is part of this branch.

The plugin schema additions also include the instance and organisation scopes, `ForgeVariableVisibility`, and the `visibility` and `selected_repository_ids` flags. Keep these as typed metadata rather than accepting arbitrary API fields.

Provider references: [GitLab instance CI/CD variables](https://docs.gitlab.com/api/instance_level_ci_variables/), [GitHub Actions secrets](https://docs.github.com/en/rest/actions/secrets), and [GitHub Actions variables](https://docs.github.com/en/rest/actions/variables).
