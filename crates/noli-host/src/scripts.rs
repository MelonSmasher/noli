//! Small portable `sh` scripts, and parsers for their output.
//! Output is NUL-separated or `key=value` lines: never parsed from `ls`.
//! Windows has no `sh`: it lists folders natively and builds the facts
//! lines itself, sharing [`sort_entries`] and [`parse_facts`].

use noli_ui_api::{FolderEntry, FolderListing};

use crate::HostFacts;

/// Argument: the folder (`~` and relative paths are under `$HOME`). Prints
/// the absolute folder, then `<is_git>` and `<name>` for each visible
/// sub-folder, all NUL-terminated.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const LIST_FOLDERS: &str = r#"p=$1
case $p in
  "~") p=$HOME ;;
  "~/"*) p="$HOME/${p#"~/"}" ;;
  /*) ;;
  *) p="$HOME/$p" ;;
esac
cd -- "$p" 2>/dev/null || { printf 'No such folder: %s\n' "$1" >&2; exit 2; }
printf '%s\0' "$(pwd)"
for e in ./*; do
  [ -d "$e" ] || continue
  if [ -e "$e/.git" ]; then g=1; else g=0; fi
  printf '%s\0%s\0' "$g" "${e#./}"
done"#;

/// Prints `key=value` lines.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const FACTS: &str = r#"printf 'os=%s\n' "$(uname -s)"
printf 'arch=%s\n' "$(uname -m)"
printf 'hostname=%s\n' "$(hostname 2>/dev/null || uname -n)"
printf 'home=%s\n' "$HOME"
printf 'omp=%s\n' "$(omp --version 2>/dev/null | head -n 1)"
printf 'git=%s\n' "$(git --version 2>/dev/null | head -n 1)""#;

/// Sorts folder entries case-insensitively, ties by exact name.
pub(crate) fn sort_entries(entries: &mut [FolderEntry]) {
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
}

#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn parse_listing(stdout: &[u8]) -> Option<FolderListing> {
    let mut fields = stdout.split(|b| *b == 0);
    let path = String::from_utf8(fields.next()?.to_vec()).ok()?;
    if !path.starts_with('/') {
        return None;
    }
    let mut entries = Vec::new();
    while let Some(flag) = fields.next() {
        if flag.is_empty() {
            break;
        }
        let name = fields.next()?;
        // Names that aren't UTF-8 can't be shown or round-tripped; skip them.
        let Ok(name) = String::from_utf8(name.to_vec()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let full = if path == "/" {
            format!("/{name}")
        } else {
            format!("{path}/{name}")
        };
        entries.push(FolderEntry {
            name,
            path: full,
            is_git: flag == b"1",
        });
    }
    sort_entries(&mut entries);
    let parent = (path != "/").then(|| match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(i) => path[..i].to_owned(),
    });
    Some(FolderListing {
        path,
        parent,
        entries,
    })
}

pub(crate) fn parse_facts(stdout: &[u8]) -> Option<HostFacts> {
    let text = String::from_utf8_lossy(stdout);
    let get = |key: &str| {
        text.lines()
            .rev()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
    };
    let os = match get("os")? {
        "Darwin" => "macos".to_owned(),
        other => other.to_lowercase(),
    };
    let non_empty = |v: Option<&str>| v.filter(|v| !v.is_empty()).map(str::to_owned);
    let omp_version =
        non_empty(get("omp")).map(|v| v.strip_prefix("omp/").unwrap_or(&v).to_owned());
    let git_version =
        non_empty(get("git")).map(|v| v.strip_prefix("git version ").unwrap_or(&v).to_owned());
    Some(HostFacts {
        os,
        arch: get("arch")?.to_owned(),
        hostname: get("hostname")?.to_owned(),
        home: get("home")?.to_owned(),
        omp_version,
        git_version,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn listing_sorts_case_insensitively_hides_dot_folders_and_finds_parent() {
        let raw = b"/home/u\x000\x00zeta\x001\x00Alpha\x000\x00.hidden\x001\x00beta\x00";
        let listing = parse_listing(raw).expect("listing");
        assert_eq!(listing.parent.as_deref(), Some("/home"));
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta", "zeta"]);
        assert_eq!(listing.entries[0].path, "/home/u/Alpha");
        let git: Vec<_> = listing.entries.iter().map(|e| e.is_git).collect();
        assert_eq!(git, [true, true, false]);

        let root = parse_listing(b"/\x000\x00usr\x00").expect("root");
        assert_eq!(root.parent, None);
        assert_eq!(root.entries[0].path, "/usr");
        assert_eq!(
            parse_listing(b"/top\x00").unwrap().parent.as_deref(),
            Some("/")
        );
        assert!(parse_listing(b"relative\x00").is_none());
    }

    #[test]
    fn facts_normalise_versions_and_os() {
        let facts = parse_facts(
            b"motd noise\nos=Darwin\narch=arm64\nhostname=workstation-a\nhome=/Users/m\nomp=omp/18.4.6\ngit=git version 2.43.0\n",
        )
        .expect("facts");
        assert_eq!(facts.os, "macos");
        assert_eq!(facts.omp_version.as_deref(), Some("18.4.6"));
        assert_eq!(facts.git_version.as_deref(), Some("2.43.0"));
        let bare = parse_facts(b"os=Linux\narch=x86_64\nhostname=h\nhome=/root\nomp=\ngit=\n")
            .expect("facts");
        assert_eq!(bare.os, "linux");
        assert_eq!(bare.omp_version, None);
        assert_eq!(bare.git_version, None);
    }
}
