//! Noli-owned, user-scope OMP reviewers. Called only on the blocking profile-preparation path.
//!
//! OMP's task/discovery.ts loads `<agentDir>/agents/*.md` as user definitions.
//! The fields below are supported by discovery/helpers.ts::parseAgentFields
//! (verified against the installed official OMP source, 2026-10-26).
use std::{io::{Read, Write}, path::Path};

const MARKER: &str = "<!-- noli-managed-agent:1 -->";
const AGENTS: [(&str, &str); 4] = [
    ("noli-reviewer", "review"),
    ("noli-council-1", "council-1"),
    ("noli-council-2", "council-2"),
    ("noli-council-3", "council-3"),
];

fn content(name: &str, role: &str) -> String {
    format!("---\nname: {name}\ndescription: Independent read-only code reviewer\nmodel: \"@{role}\"\ntools: [read, grep, glob, lsp, bash]\nspawns: []\n---\n{MARKER}\n\nReview the delegated scope independently. Inspect source and git diffs; report actionable defects with file and line references, severity, and reasoning. Distinguish observed facts from inference. Return findings to the caller, including an explicit no-findings result when appropriate.\n\nYou are read-only. Never edit, create, or delete project files, apply fixes, commit, push, post PR/MR comments, or spawn subagents. Use bash only for read-only inspection (git diff, git status) and relevant tests; never use it to mutate source or bypass the tool restrictions. Do not invoke mutating language-server operations. Tests may write only their normal disposable build/test artifacts. Do not change models or route to another role.\n")
}

pub(crate) fn ensure_bundled_agents(agent_dir: &Path) -> Result<(), String> {
    let directory = agent_dir.join("agents");
    // Do not traverse an authored symlink into an unrelated agent directory.
    match std::fs::symlink_metadata(&directory) {
        Ok(meta) if !meta.file_type().is_dir() => return Err("Native agents directory is not a real directory".into()),
        Ok(_) => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::paths::create_private_dir(&directory).map_err(|_| "Cannot prepare bundled agents directory")?;
        },
        Err(_) => return Err("Cannot inspect native agents directory".into()),
    }
    for (name, role) in AGENTS {
        let path = directory.join(format!("{name}.md"));
        let desired = content(name, role);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.file_type().is_file() || meta.len() > 64 * 1024 { continue; }
                let mut current = String::new();
                noli_platform::fs::open(&path).and_then(|file| file.take(64 * 1024 + 1).read_to_string(&mut current))
                    .map_err(|_| "Cannot read native agent definition")?;
                if !current.lines().any(|line| line == MARKER) || current == desired { continue; }
                crate::paths::write_atomic(&path, desired.as_bytes(), 0o600).map_err(|_| "Cannot update bundled agent")?;
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Publish a complete private inode without replacing a concurrently authored file.
                let mut staged = tempfile::NamedTempFile::new_in(&directory).map_err(|_| "Cannot stage bundled agent")?;
                staged.write_all(desired.as_bytes()).and_then(|_| staged.as_file().sync_all()).map_err(|_| "Cannot persist bundled agent")?;
                match staged.persist_noclobber(&path) {
                    Ok(_) => {},
                    Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {},
                    Err(_) => return Err("Cannot publish bundled agent".into()),
                }
            },
            Err(_) => return Err("Cannot inspect native agent definition".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_agents_are_the_adapter_read_only_set() {
        // The adapter refuses forge writes from exactly the agents installed here.
        assert_eq!(AGENTS.map(|(name, _)| name), noli_adapter_omp::READ_ONLY_AGENTS);
    }

    #[test]
    fn installs_all_roles_and_noop_preserves_inodes() {
        let root = tempfile::tempdir().unwrap();
        ensure_bundled_agents(root.path()).unwrap();
        for (name, role) in AGENTS {
            let path = root.path().join("agents").join(format!("{name}.md"));
            let before = std::fs::metadata(&path).unwrap().modified().unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content(name, role));
            ensure_bundled_agents(root.path()).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
        }
    }

    /// Uses the actual managed SDK (no provider calls). Set NOLI_AGENT_SMOKE_SDK
    /// to its pi-coding-agent package directory and NOLI_AGENT_SMOKE_BUN to Bun.
    #[test]
    #[ignore = "requires the real managed OMP SDK and Bun"]
    fn real_omp_discovers_user_agents_and_resolves_review() {
        let sdk = std::env::var_os("NOLI_AGENT_SMOKE_SDK").expect("NOLI_AGENT_SMOKE_SDK");
        let bun = std::env::var_os("NOLI_AGENT_SMOKE_BUN").expect("NOLI_AGENT_SMOKE_BUN");
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("agent");
        std::fs::create_dir(&agent).unwrap();
        ensure_bundled_agents(&agent).unwrap();
        let script = root.path().join("smoke.ts");
        std::fs::write(&script, r#"
import assert from 'node:assert/strict';
import { pathToFileURL } from 'node:url';
import os from 'node:os';
import path from 'node:path';
process.env.PI_CONFIG_DIR = path.relative(os.homedir(), process.cwd());
process.env.OMP_CONFIG_DIR = process.env.PI_CONFIG_DIR;
const sdk = process.env.NOLI_AGENT_SMOKE_SDK!;
const { discoverAgents } = await import(pathToFileURL(`${sdk}/src/task/discovery.ts`).href);
const { resolveConfiguredModelPatterns } = await import(pathToFileURL(`${sdk}/src/config/model-resolver.ts`).href);
const { agents } = await discoverAgents(process.cwd());
for (const [name, role] of [['noli-reviewer','review'], ...[1,2,3].map(n => [`noli-council-${n}`, `council-${n}`])]) {
  const agent = agents.find(a => a.name === name);
  assert.ok(agent, `Missing user agent ${name}`);
  assert.equal(agent.source, 'user');
  assert.deepEqual(agent.model, [`@${role}`]);
  assert.deepEqual(agent.tools, ['read','grep','glob','lsp','bash']);
  assert.deepEqual(agent.spawns ?? [], []);
  assert.ok(!agent.tools.includes("task"));
}
const roles = {review: 'smoke-provider/review-model', slow: 'smoke-provider/slow-model', default: 'smoke-provider/default-model'};
const settings = { getModelRole: role => roles[role], getModelRoles: () => roles };
assert.deepEqual(resolveConfiguredModelPatterns(['@review'], settings), ['smoke-provider/review-model']);
console.log('Prepared agents:', agents.filter(a => a.name.startsWith('noli-')).map(a => a.name).sort().join(', '));
console.log('@review =>', JSON.stringify(resolveConfiguredModelPatterns(['@review'], settings)));
console.log('NOLI_AGENT_DISCOVERY_REVIEW_OK');
"#).unwrap();
        let output = std::process::Command::new(bun)
            .arg(&script).current_dir(root.path())
            .env("NOLI_AGENT_SMOKE_SDK", sdk)
            .env("OMP_CODING_AGENT_DIR", &agent).env("PI_CODING_AGENT_DIR", &agent)
            .env("OMP_CONFIG_DIR", root.path()).env("PI_CONFIG_DIR", root.path())
            .env_remove("OMP_PROFILE").env_remove("PI_PROFILE")
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        println!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(String::from_utf8_lossy(&output.stdout).contains("NOLI_AGENT_DISCOVERY_REVIEW_OK"));
    }
    #[test]
    fn upgrades_owned_but_preserves_authored_files() {
        let root = tempfile::tempdir().unwrap();
        let agents = root.path().join("agents");
        std::fs::create_dir(&agents).unwrap();
        let authored = agents.join("noli-council-1.md");
        std::fs::write(&authored, "my authored agent").unwrap();
        let owned = agents.join("noli-reviewer.md");
        std::fs::write(&owned, format!("{MARKER}\nold version\n")).unwrap();
        ensure_bundled_agents(root.path()).unwrap();
        assert_eq!(std::fs::read_to_string(authored).unwrap(), "my authored agent");
        assert_eq!(std::fs::read_to_string(owned).unwrap(), content("noli-reviewer", "review"));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_same_name_symlink_and_rejects_symlink_directory() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("agents")).unwrap();
        let target = outside.path().join("authored.md");
        std::fs::write(&target, "authored").unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("agents/noli-reviewer.md")).unwrap();
        ensure_bundled_agents(root.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "authored");
        let second = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), second.path().join("agents")).unwrap();
        assert!(ensure_bundled_agents(second.path()).is_err());
    }
}