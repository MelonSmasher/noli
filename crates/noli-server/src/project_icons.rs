//! Repository images take precedence over forge avatars cached in server data.

#[cfg(unix)]
use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use noli_ui_api::{ProjectIconAsset, ProjectIconVariant};
use quick_xml::Reader;
use quick_xml::events::Event;

#[path = "project_icon_cache.rs"]
mod cache;
const LIMIT: usize = 16 * 1024 * 1024;
const ORIGINALS: [&str; 21] = [
    "favicon.svg", "favicon.ico", "favicon.png",
    "public/favicon.svg", "public/favicon.ico", "public/favicon.png",
    "app/favicon.ico", "app/favicon.png", "app/icon.svg", "app/icon.png", "app/icon.ico",
    "src/favicon.ico", "src/favicon.svg", "src/app/favicon.ico", "src/app/icon.svg", "src/app/icon.png",
    "assets/icon.svg", "assets/icon.png", "assets/logo.svg", "assets/logo.png", ".idea/icon.svg",
];
const LOGO_DIRS: [&str; 7] = ["", "public", "app", "src", "src/app", "assets", ".idea"];
const SOURCES: [&str; 7] = [
    "index.html", "public/index.html", "app/routes/__root.tsx", "src/routes/__root.tsx",
    "app/root.tsx", "src/root.tsx", "src/index.html",
];

const REMOTE_TTL: u64 = 5 * 60;

pub(crate) fn cleanup(data_dir: &Path, projects: &[noli_ui_api::Project]) {
    let dir = data_dir.join("project-icons");
    let mut keep = std::collections::HashSet::new();
    for project in projects {
        keep.insert(checkout_key(project));
        if let Some(identity) = &project.repository {
            let key = repository_key(identity);
            keep.insert(format!("remote-{key}")); keep.insert(format!("shared-{key}"));
        }
    }
    let _ = cache::locked(&dir, || cache::retain(&dir, &keep));
}

fn repository_key(identity: &noli_ui_api::RepositoryIdentity) -> String {
    // Match repository identity rather than a particular clone URL/path.
    if let (Some(origin), Some(stable)) = (&identity.origin, &identity.stable)
        && identity.forge == Some(stable.provider()) {
        return cache::hash(format!("native:{}:{:?}:{}", origin.0, stable.provider(), stable.provider_id()).as_bytes());
    }
    cache::hash(format!("{:?}:{}:{}", identity.forge, identity.host.to_ascii_lowercase(), identity.path).as_bytes())
}
fn checkout_key(project: &noli_ui_api::Project) -> String {
    format!("local-{}", cache::hash(project.path.as_bytes()))
}
fn load(dir: &Path, key: &str) -> Option<(Option<ProjectIconAsset>, u64)> {
    cache::locked(dir, || { cache::collect(dir); cache::load(dir, key) }).flatten()
}
fn save(dir: &Path, key: &str, asset: Option<&ProjectIconAsset>) -> bool {
    cache::locked(dir, || cache::store(dir, key, asset)).unwrap_or(false)
}
fn replace_source(dir: &Path, key: &str, repository: Option<&str>, asset: &ProjectIconAsset) {
    let _ = cache::locked(dir, || {
        let old = cache::load(dir, key).and_then(|(asset, _)| asset);
        if old.as_ref().is_some_and(|old| old == asset) && key.starts_with("local-") { return; }
        if !cache::store(dir, key, Some(asset)) { return; }
        if let (Some(old), Some(repository)) = (old, repository)
            && old.source_hash != asset.source_hash {
            let shared = format!("shared-{repository}");
            if cache::load(dir, &shared).and_then(|(asset, _)| asset).is_some_and(|shared| shared.source_hash == old.source_hash)
                && !cache::authoritative_reference(dir, &old.source_hash) { cache::remove(dir, &shared); }
        }
    });
}
fn clear_source(dir: &Path, key: &str, repository: Option<&str>) {
    let _ = cache::locked(dir, || {
        let old = cache::load(dir, key).and_then(|(asset, _)| asset);
        cache::remove(dir, key);
        if let (Some(old), Some(repository)) = (old, repository) {
            let shared = format!("shared-{repository}");
            if cache::load(dir, &shared).and_then(|(asset, _)| asset).is_some_and(|asset| asset.source_hash == old.source_hash)
                && !cache::authoritative_reference(dir, &old.source_hash) {
                cache::remove(dir, &shared);
            }
        }
    });
}
/// Cache I/O takes a blocking file lock, fsyncs and garbage-collects. Keep it
/// on the blocking pool, never on a Tokio worker.
async fn off_worker<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}
/// Records the checkout's source as `icon`, or clears it when there is none.
async fn update_source(dir: &Path, key: &str, repository: Option<String>, icon: Option<ProjectIconAsset>) {
    let (dir, key) = (dir.to_owned(), key.to_owned());
    off_worker(move || match &icon {
        Some(icon) => replace_source(&dir, &key, repository.as_deref(), icon),
        None => clear_source(&dir, &key, repository.as_deref()),
    }).await;
}
async fn load_async(dir: &Path, key: String) -> Option<(Option<ProjectIconAsset>, u64)> {
    let dir = dir.to_owned();
    off_worker(move || load(&dir, &key)).await.flatten()
}
/// Lock, GC, cached load and checkout discovery in one blocking job.
async fn discover_checkout(project: &noli_ui_api::Project, dir: &Path) -> Option<ProjectIconAsset> {
    let (dir, key, root) = (dir.to_owned(), checkout_key(project), PathBuf::from(&project.path));
    off_worker(move || {
        let cached = load(&dir, &key).and_then(|(asset, _)| asset);
        discover_cached(&root, cached.as_ref())
    }).await.flatten()
}

pub(crate) async fn project_icon(project: noli_ui_api::Project, data_dir: &Path, runtime: &crate::runtime::Runtime) -> Option<ProjectIconAsset> {
    let (id, repository) = (project.id.clone(), project.repository.as_ref().map(|identity| identity.key.clone()));
    let (icon, definitive) = resolve_icon(project, data_dir, runtime).await;
    // Only a decided answer may change the fleet catalog; a transient forge
    // failure keeps the icon it last published.
    if definitive { runtime.gateway.projects.observe_icon(&id, repository, icon.as_ref()); }
    icon
}

/// The icon and whether it is a decided answer rather than a transient gap.
async fn resolve_icon(
    project: noli_ui_api::Project,
    data_dir: &Path,
    runtime: &crate::runtime::Runtime,
) -> (Option<ProjectIconAsset>, bool) {
    let dir = data_dir.join("project-icons");
    let key = checkout_key(&project);
    let local = discover_checkout(&project, &dir).await;
    let repository = project.repository.as_ref().map(repository_key);
    update_source(&dir, &key, repository, local.clone()).await;
    if local.is_some() { return (local, true); }
    let Some(identity) = project.repository.as_ref() else { return (None, true); };
    match remote_icon(&project, &dir, runtime).await {
        Remote::Present(icon) => (Some(icon), true),
        Remote::Missing => (load_async(&dir, format!("shared-{}", repository_key(identity))).await.and_then(|(asset, _)| asset), true),
        Remote::Transient => (None, false),
    }
}

/// Cache-only replication. Check the target's checkout and forge first; imported
/// thumbnails can never replace a source controlled by the receiving machine.
pub(crate) async fn cache_import(
    project: noli_ui_api::Project,
    data_dir: &Path,
    runtime: &crate::runtime::Runtime,
    asset: ProjectIconAsset,
    replaces_source_hash: Option<String>,
    removed: bool,
) -> bool {
    if !cache::validate(&asset)
        || replaces_source_hash
            .as_deref()
            .is_some_and(|hash| !cache::valid_hash(hash))
    {
        return false;
    }
    let Some(identity) = &project.repository else {
        return false;
    };
    let dir = data_dir.join("project-icons");
    let local = discover_checkout(&project, &dir).await;
    update_source(&dir, &checkout_key(&project), Some(repository_key(identity)), local.clone()).await;
    if local.is_some() { return false; }
    if !matches!(remote_icon(&project, &dir, runtime).await, Remote::Missing) { return false; }
    let shared = format!("shared-{}", repository_key(identity));
    off_worker(move || cache::locked(&dir, || {
        let prior = cache::load(&dir, &shared).and_then(|(asset, _)| asset);
        let expected = replaces_source_hash.as_deref().unwrap_or(&asset.source_hash);
        if removed {
            if cache::authoritative_reference(&dir, expected) { return false; }
            if prior.as_ref().is_some_and(|prior| prior.source_hash != expected) {
                // Removing A means confirming A is absent, not deleting B.
                // Fence a prior replacement before acknowledging its result.
                cache::confirm_manifest_changes(&dir)
            } else {
                cache::remove(&dir, &shared)
            }
        } else {
            if replaces_source_hash.is_some() && prior.as_ref().is_some_and(|prior| prior.source_hash != expected && prior.source_hash != asset.source_hash) { return false; }
            cache::store(&dir, &shared, Some(&asset))
        }
    }).unwrap_or(false)).await.unwrap_or(false)
}

/// What the fleet project catalog may say about a project's icon without a
/// network or forge read.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CatalogIcon {
    Found(ProjectIconAsset),
    /// Neither the checkout nor, for a project without a forge avatar, the
    /// replicated shared thumbnail has one.
    Absent,
    /// Only the forge avatar `project_icon` reads can decide (GitLab projects
    /// without a checkout image). The catalog keeps what it last published.
    Unknown,
}

/// The icons `project_icon` would show, from each checkout and this machine's
/// thumbnail cache only, in `project_icon`'s precedence. Blocking: run it on
/// the blocking pool. Cache records are read under one cache lock for the
/// whole batch (never written or collected); checkouts are read after it is
/// released.
pub(crate) fn catalog_icons(
    projects: &[&noli_ui_api::Project],
    data_dir: &Path,
) -> Vec<CatalogIcon> {
    if projects.is_empty() {
        return Vec::new();
    }
    let dir = data_dir.join("project-icons");
    let shared = |project: &noli_ui_api::Project| {
        project
            .repository
            .as_ref()
            .filter(|identity| identity.forge != Some(noli_ui_api::ForgeKind::Gitlab))
            .map(|identity| format!("shared-{}", repository_key(identity)))
    };
    let read = |key: &str| cache::load(&dir, key).and_then(|(asset, _)| asset);
    let cached: Vec<(Option<ProjectIconAsset>, Option<ProjectIconAsset>)> = cache::locked(&dir, || {
        projects.iter().map(|project| (read(&checkout_key(project)), shared(*project).and_then(|key| read(&key)))).collect()
    }).unwrap_or_else(|| vec![(None, None); projects.len()]);
    projects.iter().zip(cached).map(|(project, (checkout, shared))| {
        if let Some(icon) = discover_cached(Path::new(&project.path), checkout.as_ref()) { return CatalogIcon::Found(icon); }
        match &project.repository {
            None => CatalogIcon::Absent,
            Some(identity) if identity.forge == Some(noli_ui_api::ForgeKind::Gitlab) => CatalogIcon::Unknown,
            Some(_) => shared.map_or(CatalogIcon::Absent, CatalogIcon::Found),
        }
    }).collect()
}

enum Remote { Present(ProjectIconAsset), Missing, Transient }

async fn avatar_current(runtime: &crate::runtime::Runtime, project: &noli_ui_api::Project,
    identity: &noli_ui_api::RepositoryIdentity, client: &crate::forge_accounts::AuthorizedForgeClient) -> bool {
    if runtime.project(&project.id).ok().is_none_or(|current| current.path != project.path || current.repository.as_ref() != Some(identity)) { return false; }
    runtime.discover_forge_repository(&project.id, &project.path).await.ok().flatten().as_ref() == Some(identity)
        && client.ensure_current().await.is_ok()
}
async fn remote_icon(project: &noli_ui_api::Project, dir: &Path, runtime: &crate::runtime::Runtime) -> Remote {
    let Some(identity) = project.repository.as_ref() else { return Remote::Missing; };
    if identity.forge != Some(noli_ui_api::ForgeKind::Gitlab) { return Remote::Missing; }
    let Ok(Some(live)) = runtime.discover_forge_repository(&project.id, &project.path).await else { return Remote::Transient; };
    if live != *identity { return Remote::Transient; }
    let Ok((client, context)) = runtime.native_change_client(identity).await else { return Remote::Transient; };
    if !avatar_current(runtime, project, identity, &client).await { return Remote::Transient; }
    let repository = repository_key(identity);
    let key = format!("remote-{}", cache::hash(format!("{repository}:{context:?}").as_bytes()));
    let cached = load_async(dir, key.clone()).await;
    if let Some((asset, checked)) = &cached
        && cache::fresh(*checked, REMOTE_TTL) {
        if asset.is_none() {
            let (failure_dir, failure_key) = (dir.to_owned(), key.clone());
            if off_worker(move || cache::locked(&failure_dir, || cache::failed(&failure_dir, &failure_key)).unwrap_or(true)).await.unwrap_or(true) { return Remote::Transient; }
        }
        return asset.clone().map_or(Remote::Missing, Remote::Present);
    }
    let stale = cached.and_then(|(asset, _)| asset);
    let cancel = tokio_util::sync::CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let metadata = noli_forge::repository_avatar(&client, &context, &cancel).await;
    if !avatar_current(runtime, project, identity, &client).await { return Remote::Transient; }
    match metadata {
        Ok(Some(_)) => {},
        Ok(None) | Err(noli_forge::ForgeError::NotFound(_)) => {
            record_missing(dir, &key, repository).await;
            return Remote::Missing;
        }
        Err(_) => {
            return stale.map_or(Remote::Transient, Remote::Present);
        }
    };
    let response = noli_forge::gitlab_avatar_bytes(&client, &context, LIMIT, &cancel).await;
    if !avatar_current(runtime, project, identity, &client).await { return Remote::Transient; }
    let bytes = match response {
        Ok(bytes) if remote_mime(&bytes).is_some() => bytes,
        _ => return stale.map_or(Remote::Transient, Remote::Present),
    };
    let path = format!("forge/{repository}");
    let icon = if let Some(icon) = stale.as_ref().filter(|icon| icon.source_hash == cache::hash(&bytes)) {
        Some(icon.clone())
    } else {
        tokio::task::spawn_blocking(move || thumbnails(path, &bytes)).await.ok().flatten()
    };
    if !avatar_current(runtime, project, identity, &client).await { return Remote::Transient; }
    match icon {
        Some(icon) => {
            let (dir, key, cached) = (dir.to_owned(), key.clone(), icon.clone());
            off_worker(move || replace_source(&dir, &key, Some(&repository), &cached)).await;
            Remote::Present(icon)
        }
        None => { record_missing(dir, &key, repository).await; Remote::Missing }
    }
}
async fn record_missing(dir: &Path, key: &str, repository: String) {
    let (dir, key) = (dir.to_owned(), key.to_owned());
    off_worker(move || { clear_source(&dir, &key, Some(&repository)); save(&dir, &key, None); }).await;
}

fn remote_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { Some("image/png") }
    else if bytes.starts_with(b"\xff\xd8\xff") && bytes.ends_with(b"\xff\xd9") { Some("image/jpeg") }
    else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { Some("image/gif") }
    else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { Some("image/webp") }
    else if valid_svg(bytes) { Some("image/svg+xml") }
    else { None }
}


#[cfg(test)]
pub(crate) fn discover(project: &Path) -> Option<ProjectIconAsset> { discover_cached(project, None) }

fn discover_cached(project: &Path, cached: Option<&ProjectIconAsset>) -> Option<ProjectIconAsset> {
    let root = project.canonicalize().ok()?;
    if !root.is_dir() {
        return None;
    }
    for relative in ORIGINALS {
        if let Some(icon) = image(&root, Path::new(relative), cached) {
            return Some(icon);
        }
    }
    for directory in LOGO_DIRS {
        for extension in ["svg", "png", "ico"] {
            let relative = Path::new(directory).join(format!("logo.{extension}"));
            if ORIGINALS.iter().any(|original| Path::new(original) == relative) {
                continue;
            }
            if let Some(icon) = image(&root, &relative, cached) {
                return Some(icon);
            }
        }
    }
    for source in SOURCES {
        let Some((_, bytes)) = bounded_file(&root, Path::new(source)) else { continue; };
        let Ok(text) = std::str::from_utf8(&bytes) else { continue; };
        for href in references(text) {
            for relative in reference_paths(source, &href) {
                if let Some(icon) = image(&root, &relative, cached) {
                    return Some(icon);
                }
            }
        }
    }
    None
}

/// Unix: resolve symlinks first, then open the canonical path component by
/// component with NOFOLLOW. A replaced directory cannot redirect the read
/// outside root. NONBLOCK plus regular-file checks also prevent a FIFO/device
/// from blocking.
fn bounded_file(root: &Path, relative: &Path) -> Option<(PathBuf, Vec<u8>)> {
    if relative.is_absolute() {
        return None;
    }
    #[cfg(unix)]
    let canonical = root.join(relative).canonicalize().ok()?;
    #[cfg(unix)]
    let (inside, file) = {
        let inside = canonical.strip_prefix(root).ok()?;
        let mut components = inside.components().peekable();
        let mut file = OpenOptions::new().read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
            .open(root).ok()?;
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else { return None; };
            let mut flags = nix::fcntl::OFlag::O_RDONLY
                | nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK
                | nix::fcntl::OFlag::O_CLOEXEC;
            if components.peek().is_some() {
                flags |= nix::fcntl::OFlag::O_DIRECTORY;
            }
            let descriptor = nix::fcntl::openat(&file, Path::new(name), flags, nix::sys::stat::Mode::empty()).ok()?;
            file = File::from(descriptor);
        }
        (inside, file)
    };
    // Windows: never canonicalize repository content. Resolving a link
    // opens its target, and a link to `\\server\share` or `\\.\pipe\x` would
    // hand Noli's credentials to whoever answers. Resolve `.` and `..`
    // lexically, then open name by name refusing every link on the way.
    #[cfg(windows)]
    let (inside, file) = {
        let mut inside = PathBuf::new();
        for component in relative.components() {
            match component {
                Component::Normal(name) => inside.push(name),
                Component::CurDir => {},
                Component::ParentDir => if !inside.pop() { return None; },
                Component::Prefix(_) | Component::RootDir => return None,
            }
        }
        let file = noli_platform::fs::open_beneath_without_links(root, &inside).ok()?;
        (inside, file)
    };
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((LIMIT + 1) as u64).read_to_end(&mut bytes).ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    // Borrowed from the canonical path on Unix, built on Windows.
    Some((PathBuf::from(inside), bytes))
}

fn image(root: &Path, relative: &Path, cached: Option<&ProjectIconAsset>) -> Option<ProjectIconAsset> {
    let (path, bytes) = bounded_file(root, relative)?;
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => {},
        "ico" if bytes.len() >= 6 && bytes[..4] == [0, 0, 1, 0] => {},
        "svg" if valid_svg(&bytes) => {},
        _ => return None,
    }
    let path = path.to_str()?.replace('\\', "/");
    if let Some(icon) = cached.filter(|icon| icon.path == path && icon.source_hash == cache::hash(&bytes)) { return Some(icon.clone()); }
    thumbnails(path, &bytes)
}

fn thumbnails(path: String, bytes: &[u8]) -> Option<ProjectIconAsset> {
    if bytes.len() > LIMIT { return None; }
    let mut variants = Vec::with_capacity(cache::SIZES.len());
    if valid_svg(bytes) {
        let mut options = resvg::usvg::Options::default();
        // Both embedded and external images are disabled: no hidden allocations,
        // local-file reads, networking or recursively embedded SVG resources.
        options.image_href_resolver.resolve_string = Box::new(|_, _| None);
        options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
        let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
        let size = tree.size();
        if size.width() > 4096.0 || size.height() > 4096.0 || size.width() * size.height() > 16_000_000.0 { return None; }
        for side in cache::SIZES {
            let scale = (side as f32 / size.width()).min(side as f32 / size.height());
            let transform = resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale,
                (side as f32 - size.width() * scale) / 2.0, (side as f32 - size.height() * scale) / 2.0);
            let mut pixmap = resvg::tiny_skia::Pixmap::new(side, side)?;
            resvg::render(&tree, transform, &mut pixmap.as_mut());
            variants.push(variant(side, pixmap.encode_png().ok()?));
        }
    } else {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        // Construct one bounded decoder and inspect dimensions before pixels.
        let decoder = reader.into_decoder().ok()?;
        let dimensions = image::ImageDecoder::dimensions(&decoder);
        if dimensions.0 == 0 || dimensions.1 == 0 || u64::from(dimensions.0) * u64::from(dimensions.1) > 16_000_000 { return None; }
        let decoded = image::DynamicImage::from_decoder(decoder).ok()?;
        for side in cache::SIZES {
            let fitted = decoded.resize(side, side, image::imageops::FilterType::Lanczos3).to_rgba8();
            let mut canvas = image::RgbaImage::new(side, side);
            image::imageops::overlay(&mut canvas, &fitted, i64::from((side - fitted.width()) / 2), i64::from((side - fitted.height()) / 2));
            let mut png = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(canvas).write_to(&mut png, image::ImageFormat::Png).ok()?;
            variants.push(variant(side, png.into_inner()));
        }
    }
    let data_url = variants.iter().find(|variant| variant.size == 32)?.data_url.clone();
    let asset = ProjectIconAsset { path, data_url, source_hash: cache::hash(bytes), variants };
    cache::validate(&asset).then_some(asset)
}
fn variant(size: u32, bytes: Vec<u8>) -> ProjectIconVariant {
    ProjectIconVariant { size, hash: cache::hash(&bytes), data_url: format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)) }
}

fn valid_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false; };
    let mut reader = Reader::from_str(text.trim_start_matches('\u{feff}'));
    let mut depth = 0usize;
    let mut seen_root = false;
    let mut elements = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                elements += 1;
                if elements > 100_000 || depth >= 128 { return false; }
                if depth == 0 {
                    if seen_root || element.name().as_ref() != "svg" { return false; }
                    seen_root = true;
                }
                if !safe_svg_element(&element) { return false; }
                depth += 1;
            }
            Ok(Event::Empty(element)) => {
                elements += 1;
                if elements > 100_000 { return false; }
                if depth == 0 {
                    if seen_root || element.name().as_ref() != "svg" { return false; }
                    seen_root = true;
                }
                if !safe_svg_element(&element) { return false; }
            }
            Ok(Event::End(_)) => {
                if depth == 0 { return false; }
                depth -= 1;
            }
            Ok(Event::Text(text)) if depth == 0 => {
                if !text.as_ref().as_bytes().iter().all(u8::is_ascii_whitespace) { return false; }
            }
            Ok(Event::CData(_) | Event::GeneralRef(_)) if depth == 0 => return false,
            Ok(Event::DocType(_)) | Err(_) => return false,
            Ok(Event::Eof) => return seen_root && depth == 0,
            _ => {}
        }
    }
}

fn safe_svg_element(element: &quick_xml::events::BytesStart<'_>) -> bool {
    if matches!(element.local_name().as_ref(), "script" | "foreignObject") { return false; }
    element.attributes().all(|attribute| {
        let Ok(attribute) = attribute else { return false; };
        let key = attribute.key.local_name();
        let name = key.as_ref();
        if name.len() >= 2 && name[..2].eq_ignore_ascii_case("on") { return false; }
        let value = attribute.value.as_ref();
        if matches!(name, "href" | "src") && !value.is_empty() && !value.starts_with('#') { return false; }
        true
    })
}

fn reference_paths(source: &str, href: &str) -> Vec<PathBuf> {
    let href = href.trim();
    // Schemes, protocol-relative URLs, data URLs and Windows paths are never
    // local asset references. Query/fragment suffixes do not name files.
    if href.is_empty() || href.starts_with("//") || href.contains(':') || href.contains('\\') {
        return Vec::new();
    }
    let path = href.split(['?', '#']).next().unwrap_or_default();
    if path.is_empty() { return Vec::new(); }
    let relative = Path::new(path.trim_start_matches('/'));
    let mut candidates = Vec::with_capacity(3);
    if path.starts_with('/') {
        candidates.push(Path::new("public").join(relative));
        candidates.push(relative.to_owned());
    } else {
        candidates.push(Path::new(source).parent().unwrap_or(Path::new("")).join(relative));
        candidates.push(Path::new("public").join(relative));
        candidates.push(relative.to_owned());
    }
    candidates
}

#[derive(Debug)]
enum Token<'a> {
    Value(&'a str),
    Punct(u8),
}

/// Literal-only tokenization is intentionally not JavaScript execution. It
/// handles quoted HTML/JSX attributes and `links: [{ rel: 'icon', href: ... }]`.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let bytes = text.as_bytes();
    let mut result = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte.is_ascii_whitespace() { at += 1; continue; }
        if bytes[at..].starts_with(b"//") {
            while at < bytes.len() && bytes[at] != b'\n' { at += 1; }
            continue;
        }
        if bytes[at..].starts_with(b"/*") {
            at += 2;
            while at + 1 < bytes.len() && !bytes[at..].starts_with(b"*/") { at += 1; }
            at = (at + 2).min(bytes.len());
            continue;
        }
        if byte == b'\'' || byte == b'"' {
            at += 1;
            let start = at;
            let mut literal = true;
            while at < bytes.len() && bytes[at] != byte {
                if bytes[at] == b'\\' {
                    literal = false;
                    at += 1;
                }
                at += 1;
            }
            if at < bytes.len() && literal {
                result.push(Token::Value(&text[start..at]));
            }
            at = (at + 1).min(bytes.len());
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'/' | b'.') {
            let start = at;
            at += 1;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric()
                || matches!(bytes[at], b'_' | b'-' | b'/' | b'.' | b'?' | b'#')) {
                at += 1;
            }
            result.push(Token::Value(&text[start..at]));
        } else {
            result.push(Token::Punct(byte));
            at += 1;
        }
    }
    result
}

fn declared_icon(tokens: &[Token<'_>], separator: u8) -> Option<String> {
    let mut rel = None;
    let mut href = None;
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Punct(b'{' | b'[' | b'(') => { depth += 1; continue; }
            Token::Punct(b'}' | b']' | b')') => { depth = depth.saturating_sub(1); continue; }
            _ => {}
        }
        if depth != 0 { continue; }
        let Token::Value(key) = token else { continue; };
        if !matches!(tokens.get(index + 1), Some(Token::Punct(value)) if *value == separator) { continue; }
        let value_index = index + 2;
        let value = match tokens.get(value_index) {
            Some(Token::Value(value)) => Some(*value),
            // JSX's href={'/icon.svg'} and rel={"icon"}.
            Some(Token::Punct(b'{')) if separator == b'=' => match (tokens.get(value_index + 1), tokens.get(value_index + 2)) {
                (Some(Token::Value(value)), Some(Token::Punct(b'}'))) => Some(*value),
                _ => None,
            },
            _ => None,
        };
        match *key {
            "rel" => rel = value,
            "href" => href = value,
            _ => {}
        }
    }
    let rel = rel?;
    if rel.eq_ignore_ascii_case("icon") || rel.eq_ignore_ascii_case("shortcut icon") {
        href.map(str::to_owned)
    } else {
        None
    }
}

fn references(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    // Quote-aware HTML/JSX tag bounds, preserving declaration order.
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at..].starts_with(b"<!--") {
            at += 4;
            while at + 2 < bytes.len() && !bytes[at..].starts_with(b"-->") { at += 1; }
            at = (at + 3).min(bytes.len());
            continue;
        }
        if bytes[at] != b'<' { at += 1; continue; }
        let start = at + 1;
        let mut end = start;
        let mut quote = None;
        while end < bytes.len() {
            match (quote, bytes[end]) {
                (Some(value), byte) if value == byte => quote = None,
                (None, b'\'' | b'"') => quote = Some(bytes[end]),
                (None, b'>') => break,
                _ => {}
            }
            end += 1;
        }
        if end == bytes.len() { break; }
        let tag = &text[start..end];
        let tag_tokens = tokens(tag);
        if let Some(Token::Value(name)) = tag_tokens.first()
            && name.eq_ignore_ascii_case("link")
            && let Some(href) = declared_icon(&tag_tokens[1..], b'=') { found.push((start, href)); }
        at = end + 1;
    }
    // Each object is inspected independently, so unrelated nested properties
    // cannot accidentally supply the rel/href pair.
    let source_tokens = tokens(text);
    let mut starts = Vec::new();
    for (index, token) in source_tokens.iter().enumerate() {
        match token {
            Token::Punct(b'{') => starts.push(index + 1),
            Token::Punct(b'}') => {
                if let Some(start) = starts.pop()
                    && let Some(href) = declared_icon(&source_tokens[start..index], b':') {
                        // Tokens borrow source text; recover order from the
                        // first value rather than from closing-brace order.
                        let offset = source_tokens[start..index].iter().find_map(|token| match token {
                            Token::Value(value) => Some(value.as_ptr() as usize - text.as_ptr() as usize),
                            _ => None,
                        }).unwrap_or(text.len());
                        found.push((offset, href));
                    }
            }
            _ => {}
        }
    }
    found.sort_by_key(|(offset, _)| *offset);
    found.into_iter().map(|(_, href)| href).collect()
}

#[cfg(test)]
fn icon_runtime(data: &Path) -> std::sync::Arc<crate::runtime::Runtime> {
    use std::sync::Arc;
    use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
    Runtime::with_factory(Arc::new(noli_core::Core::open(&data.join("state.db")).unwrap()), RuntimeConfig {
        identity: ServerIdentity { server_id:"icon-test".into(),server_version:"test".into(),started_ms:0 },
        data_dir:data.to_owned(),host:noli_host::Host::local(),launcher:Arc::new(noli_adapter_omp::LocalLauncher::default()),omp_path:None,
        secrets:Arc::new(crate::secrets::FileStore::new(data.join("secrets.json"))),live:Arc::new(|_,_|{}),
    }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"50\"><rect width=\"100\" height=\"50\" fill=\"red\"/></svg>";
    fn raster(format: image::ImageFormat) -> Vec<u8> {
        let mut output = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]))).write_to(&mut output, format).unwrap();
        output.into_inner()
    }

    fn put(root: &Path, path: &str, data: &[u8]) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }


    #[test]
    fn avatar_rejects_login_html() {
        assert!(remote_mime(b"<html>login</html>").is_none());
    }

    #[tokio::test]
    async fn github_ignores_owner_avatar_cache_but_keeps_repository_icons() {
        let root = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let identity = noli_ui_api::RepositoryIdentity {
            origin: None,
            stable: None,
            forge: Some(noli_ui_api::ForgeKind::Github),
            host: "github.com".into(),
            path: "g/r".into(),
            key: String::new(),
            remote: String::new(),
            web_url: None,
        };
        let project = noli_ui_api::Project {
            id: "github".into(),
            revision: noli_ui_api::Cursor(0),
            name: "github".into(),
            path: root.path().to_str().unwrap().into(),
            is_git: true,
            default_branch: None,
            clone: None,
            repository: Some(identity),
        };
        let runtime = icon_runtime(data.path());
        assert_eq!(project_icon(project.clone(), data.path(), &runtime).await, None);
        put(root.path(), "logo.svg", SVG);
        assert_eq!(project_icon(project, data.path(), &runtime).await.unwrap().path, "logo.svg");
    }


    #[test]
    fn original_order_is_preserved_before_all_logos() {
        let root = tempfile::tempdir().unwrap();
        put(root.path(), "logo.svg", SVG);
        for path in ORIGINALS.iter().rev() {
            let bytes = match Path::new(path).extension().unwrap().to_str().unwrap() {
                "png" => raster(image::ImageFormat::Png), "ico" => raster(image::ImageFormat::Ico), _ => SVG.to_vec(),
            };
            put(root.path(), path, &bytes);
            assert_eq!(discover(root.path()).unwrap().path, *path);
        }
    }

    #[test]
    fn all_added_logos_are_discovered_in_directory_then_extension_order() {
        let root = tempfile::tempdir().unwrap();
        for directory in LOGO_DIRS.iter().rev() {
            for extension in ["ico", "png", "svg"] {
                let path = Path::new(directory).join(format!("logo.{extension}"));
                if ORIGINALS.iter().any(|original| Path::new(original) == path) { continue; }
                let bytes = match extension { "png" => raster(image::ImageFormat::Png), "ico" => raster(image::ImageFormat::Ico), _ => SVG.to_vec() };
                put(root.path(), path.to_str().unwrap(), &bytes);
                // Icon paths always use `/`, also on Windows.
                assert_eq!(discover(root.path()).unwrap().path, path.to_str().unwrap().replace('\\', "/"));
            }
        }
    }

    #[test]
    fn html_and_object_source_refs_are_local_and_ordered() {
        for source in SOURCES {
            let root = tempfile::tempdir().unwrap();
            put(root.path(), "public/brand.svg", SVG);
            put(root.path(), source, br#"<link href="https://example.com/logo.svg" rel="icon"><link rel="apple-touch-icon" href="/ignored.svg"><link href="/brand.svg?v=1#icon" rel="shortcut icon">"#);
            assert_eq!(discover(root.path()).unwrap().path, "public/brand.svg");
        }
        let root = tempfile::tempdir().unwrap();
        put(root.path(), "public/metadata.svg", SVG);
        put(root.path(), "src/routes/__root.tsx", br#"export const Route = createRootRoute({ head: () => ({ links: [{ rel: 'icon', href: '/missing.svg' }, { href: '/metadata.svg', rel: 'icon' }] }) });"#);
        assert_eq!(discover(root.path()).unwrap().path, "public/metadata.svg");
        assert_eq!(references(r#"<link rel={'icon'} href={"/one.svg"}/><link href=/two.svg rel=icon>"#), ["/one.svg", "/two.svg"]);
    }

    #[test]
    fn source_relative_assets_and_root_assets_are_supported() {
        let root = tempfile::tempdir().unwrap();
        put(root.path(), "src/brand.svg", SVG);
        put(root.path(), "src/index.html", br#"<link rel="icon" href="./brand.svg">"#);
        assert_eq!(discover(root.path()).unwrap().path, "src/brand.svg");
        put(root.path(), "custom.svg", SVG);
        put(root.path(), "index.html", br#"<link rel="icon" href="/custom.svg">"#);
        assert_eq!(discover(root.path()).unwrap().path, "custom.svg");
    }

    #[test]
    fn missing_broken_oversized_and_directory_candidates_fall_through() {
        let root = tempfile::tempdir().unwrap();
        assert!(discover(root.path()).is_none());
        put(root.path(), "favicon.svg", b"<svg><broken></svg>");
        put(root.path(), "favicon.ico", b"not an icon");
        put(root.path(), "favicon.png", &vec![b'x'; LIMIT + 1]);
        std::fs::create_dir_all(root.path().join("public/favicon.svg")).unwrap();
        put(root.path(), "public/favicon.ico", &raster(image::ImageFormat::Ico));
        let asset = discover(root.path()).unwrap();
        assert_eq!(asset.path, "public/favicon.ico");
        assert!(cache::validate(&asset));
        assert!(!valid_svg(b"<html><svg/></html>"));
        assert!(!valid_svg(b"<svg/> trailing"));
        assert!(!valid_svg(b"<!DOCTYPE svg><svg/>"));
    }

    #[test]
    fn source_size_remote_urls_and_unrelated_metadata_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        put(root.path(), "custom.svg", SVG);
        put(root.path(), "index.html", &vec![b'x'; LIMIT + 1]);
        put(root.path(), "src/root.tsx", br#"const links = [{ rel: 'icon', href: 'data:image/svg+xml,<svg/>' }, { rel: 'icon', href: '//host/custom.svg' }, { rel: 'stylesheet', href: '/custom.svg' }, { rel: 'icon', child: { href: '/custom.svg' } }];"#);
        assert!(discover(root.path()).is_none());
        put(root.path(), "src/index.html", br#"<link rel="icon" href="/custom.svg">"#);
        assert_eq!(discover(root.path()).unwrap().path, "custom.svg");
    }

    // Unix only: symbolic link and FIFO fixtures.
    #[cfg(unix)]
    #[test]
    fn escaped_paths_and_symlinks_cannot_read_outside_project() {
        use std::os::unix::fs::symlink;
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("project");
        std::fs::create_dir(&root).unwrap();
        put(parent.path(), "outside.svg", SVG);
        symlink(parent.path().join("outside.svg"), root.join("favicon.svg")).unwrap();
        symlink(parent.path(), root.join("public")).unwrap();
        put(&root, "index.html", br#"<link rel="icon" href="../outside.svg"><link rel="icon" href="/outside.svg">"#);
        assert!(discover(&root).is_none());
        assert!(bounded_file(&root.canonicalize().unwrap(), Path::new("../outside.svg")).is_none());
        put(&root, "assets/inside.svg", SVG);
        symlink(root.join("assets/inside.svg"), root.join("logo.svg")).unwrap();
        assert_eq!(discover(&root).unwrap().path, "assets/inside.svg");
    }

    #[cfg(unix)]
    #[test]
    fn special_files_and_nested_search_are_not_candidates() {
        let root = tempfile::tempdir().unwrap();
        nix::unistd::mkfifo(&root.path().join("favicon.svg"), nix::sys::stat::Mode::S_IRUSR).unwrap();
        put(root.path(), "nested/favicon.svg", SVG);
        assert!(discover(root.path()).is_none());
        put(root.path(), "logo.svg", SVG);
        assert_eq!(discover(root.path()).unwrap().path, "logo.svg");
    }

    /// Windows refuses every link in repository content before following
    /// it: a junction out of the project, and a symbolic link to a pipe that
    /// another user could serve. `..` is resolved by name.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_links_are_never_followed_and_pipes_never_contacted() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("project");
        std::fs::create_dir(&root).unwrap();
        put(parent.path(), "outside.svg", SVG);
        let made = std::process::Command::new("cmd").arg("/c").arg("mklink").arg("/J").arg(root.join("public")).arg(parent.path()).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        put(&root, "index.html", br#"<link rel="icon" href="../outside.svg"><link rel="icon" href="/outside.svg">"#);
        assert!(discover(&root).is_none());
        assert!(bounded_file(&root.canonicalize().unwrap(), Path::new("../outside.svg")).is_none());

        let pipe = format!(r"\\.\pipe\noli-icon-test-{}", uuid::Uuid::new_v4().simple());
        let server = tokio::net::windows::named_pipe::ServerOptions::new().first_pipe_instance(true).create(&pipe).unwrap();
        match std::os::windows::fs::symlink_file(&pipe, root.join("favicon.svg")) {
            Ok(()) => {
                assert!(discover(&root).is_none());
                let connected = tokio::time::timeout(std::time::Duration::from_millis(100), server.connect()).await;
                assert!(connected.is_err(), "the icon search must not open the pipe");
            }
            Err(error) => eprintln!("no symbolic link privilege ({error}); checked the junction only"),
        }

        put(&root, "brand/inside.svg", SVG);
        put(&root, "src/index.html", br#"<link rel="icon" href="../brand/inside.svg">"#);
        std::fs::remove_file(root.join("index.html")).unwrap();
        assert_eq!(discover(&root).unwrap().path, "brand/inside.svg");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod cache_tests {
    use super::*;
    fn project(root: &Path) -> noli_ui_api::Project {
        noli_ui_api::Project {
            id: root.to_string_lossy().into_owned(),
            revision: noli_ui_api::Cursor(0),
            name: "fixture".into(),
            path: root.to_string_lossy().into_owned(),
            is_git: true,
            default_branch: None,
            clone: None,
            repository: Some(noli_ui_api::RepositoryIdentity {
                origin: None,
                stable: None,
                forge: Some(noli_ui_api::ForgeKind::Github),
                host: "github.com".into(),
                path: "g/r".into(),
                key: "github.com/g/r".into(),
                remote: String::new(),
                web_url: None,
            }),
        }
    }
    fn png(width: u32, height: u32, seed: u8) -> Vec<u8> {
        let mut pixels = image::RgbaImage::new(width, height);
        let mut random = u32::from(seed) + 1;
        for pixel in pixels.pixels_mut() {
            random ^= random << 13; random ^= random >> 17; random ^= random << 5;
            *pixel = image::Rgba([random as u8, (random >> 8) as u8, (random >> 16) as u8, 255]);
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(pixels).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }
    #[tokio::test]
    async fn large_source_reuses_persistent_variants_changes_and_reclaims_old_content() {
        let root = tempfile::tempdir().unwrap(); let data = tempfile::tempdir().unwrap();
        let runtime = icon_runtime(data.path());
        let project = project(root.path());
        let source = png(1024, 1024, 7);
        assert!(source.len() > 256 * 1024);
        std::fs::write(root.path().join("logo.png"), &source).unwrap();
        let first = project_icon(project.clone(), data.path(), &runtime)
            .await
            .unwrap();
        assert_eq!(first.source_hash, cache::hash(&source));
        assert!(cache::validate(&first));
        let dir = data.path().join("project-icons");
        let png_path = dir
            .join("png")
            .join(format!("{}.png", first.variants[0].hash));
        let modified = std::fs::metadata(&png_path).unwrap().modified().unwrap();
        // No in-memory cache participates: a new lookup reconstructs persisted data.
        assert_eq!(project_icon(project.clone(), data.path(), &runtime).await, Some(first.clone()));
        assert_eq!(std::fs::metadata(&png_path).unwrap().modified().unwrap(), modified);
        std::fs::write(root.path().join("logo.png"), png(600, 300, 9)).unwrap();
        let changed = project_icon(project.clone(), data.path(), &runtime).await.unwrap();
        assert_ne!(changed.source_hash, first.source_hash);
        for old in first.variants { if !changed.variants.iter().any(|new| new.hash == old.hash) { assert!(!dir.join("png").join(format!("{}.png", old.hash)).exists()); } }
        let default = image::load_from_memory(&base64::engine::general_purpose::STANDARD.decode(changed.data_url.strip_prefix("data:image/png;base64,").unwrap()).unwrap()).unwrap().to_rgba8();
        assert_eq!(default.get_pixel(0, 0).0[3], 0, "non-square originals have transparent padding");
        std::fs::remove_file(root.path().join("logo.png")).unwrap();
        assert_eq!(project_icon(project, data.path(), &runtime).await, None);
        assert_eq!(std::fs::read_dir(dir.join("png")).unwrap().count(), 0);
    }
    #[tokio::test]
    async fn imports_validate_replace_clear_and_respect_checkout_authority() {
        let root = tempfile::tempdir().unwrap(); let other = tempfile::tempdir().unwrap(); let data = tempfile::tempdir().unwrap();
        let runtime = icon_runtime(data.path());
        let target = project(root.path()); let peer = project(other.path());
        let first = thumbnails("logo.png".into(), &png(40, 20, 1)).unwrap();
        let mut bad = first.clone(); bad.variants[0].hash = "0".repeat(64);
        assert!(!cache_import(target.clone(), data.path(), &runtime, bad, None, false).await);
        let mut bad = first.clone(); bad.variants[0] = bad.variants[1].clone();
        assert!(!cache_import(target.clone(), data.path(), &runtime, bad, None, false).await);
        let mut bad = first.clone(); bad.data_url = String::new();
        assert!(!cache_import(target.clone(), data.path(), &runtime, bad, None, false).await);
        let mut bad = first.clone(); bad.source_hash = "A".repeat(64);
        assert!(!cache_import(target.clone(), data.path(), &runtime, bad, None, false).await);
        let mut bad = first.clone(); bad.variants[0].size = 17;
        assert!(!cache_import(target.clone(), data.path(), &runtime, bad, None, false).await);
        let mut bad = first.clone(); bad.variants[0].data_url = "data:image/png;base64,".to_owned() + &"A".repeat(128 * 1024);
        assert!(!cache_import(target.clone(), data.path(), &runtime, bad, None, false).await);
        assert!(cache_import(target.clone(), data.path(), &runtime, first.clone(), None, false).await);
        assert_eq!(project_icon(target.clone(), data.path(), &runtime).await, Some(first.clone()));
        // A separate checkout's current content must keep its blobs alive.
        std::fs::write(other.path().join("logo.png"), png(40, 20, 1)).unwrap();
        assert_eq!(project_icon(peer.clone(), data.path(), &runtime).await.unwrap().source_hash, first.source_hash);
        let second = thumbnails("logo.png".into(), &png(40, 20, 2)).unwrap();
        assert!(
            cache_import(
                target.clone(),
                data.path(),
                &runtime,
                second.clone(),
                Some(first.source_hash.clone()),
                false
            )
            .await
        );
        let dir = data.path().join("project-icons");
        assert!(
            dir.join("png")
                .join(format!("{}.png", first.variants[0].hash))
                .exists()
        );
        assert!(
            !cache_import(
                target.clone(),
                data.path(),
                &runtime,
                first.clone(),
                None,
                true
            )
            .await,
            "another checkout's authority still refuses removal of a superseded shared hash"
        );
        assert_eq!(
            project_icon(target.clone(), data.path(), &runtime).await,
            Some(second.clone())
        );
        assert!(
            cache_import(
                target.clone(),
                data.path(),
                &runtime,
                second.clone(),
                None,
                true
            )
            .await
        );
        assert!(
            cache_import(
                target.clone(),
                data.path(),
                &runtime,
                second.clone(),
                None,
                true
            )
            .await,
            "replayed removal of absent content is acknowledged"
        );
        assert!(
            !cache_import(
                target.clone(),
                data.path(),
                &runtime,
                first.clone(),
                None,
                true
            )
            .await,
            "absent shared content still cannot acknowledge removal of an authoritative hash"
        );
        assert_eq!(
            project_icon(target.clone(), data.path(), &runtime).await,
            None
        );
        assert!(
            dir.join("png")
                .join(format!("{}.png", first.variants[0].hash))
                .exists()
        );
        assert!(!cache_import(peer.clone(), data.path(), &runtime, second, None, false).await);
        std::fs::remove_file(other.path().join("logo.png")).unwrap();
        assert_eq!(project_icon(peer, data.path(), &runtime).await, None);
        std::fs::write(dir.join("png").join("orphan.png"), b"partial").unwrap();
        std::fs::write(dir.join("records").join(".partial"), b"partial").unwrap();
        let _ = project_icon(target, data.path(), &runtime).await;
        assert_eq!(std::fs::read_dir(dir.join("png")).unwrap().count(), 0);
        assert!(!dir.join("records").join(".partial").exists());
    }
    #[tokio::test]
    async fn superseded_removal_acknowledges_absence_preserves_current_and_allows_fallback() {
        let root = tempfile::tempdir().unwrap(); let data = tempfile::tempdir().unwrap();
        let runtime = icon_runtime(data.path());
        let target = project(root.path());
        let first = thumbnails("logo.png".into(), &png(40, 20, 1)).unwrap();
        let second = thumbnails("logo.png".into(), &png(40, 20, 2)).unwrap();
        let fallback = thumbnails("logo.png".into(), &png(40, 20, 3)).unwrap();
        assert!(cache_import(target.clone(), data.path(), &runtime, first.clone(), None, false).await);
        assert!(cache_import(target.clone(), data.path(), &runtime, second.clone(), Some(first.source_hash.clone()), false).await);
        assert!(cache_import(target.clone(), data.path(), &runtime, first.clone(), None, true).await, "A is already absent when the current shared icon is B");
        assert_eq!(project_icon(target.clone(), data.path(), &runtime).await, Some(second.clone()), "acknowledgement must not remove B");
        assert!(cache_import(target.clone(), data.path(), &runtime, first.clone(), Some(first.source_hash.clone()), true).await, "guarded replay also acknowledges A's absence");
        assert!(!cache_import(target.clone(), data.path(), &runtime, fallback.clone(), Some(first.source_hash), false).await, "replacement still requires the current B guard");
        assert_eq!(project_icon(target.clone(), data.path(), &runtime).await, Some(second.clone()));
        assert!(cache_import(target.clone(), data.path(), &runtime, fallback.clone(), Some(second.source_hash), false).await);
        assert_eq!(project_icon(target, data.path(), &runtime).await, Some(fallback));
    }
    #[tokio::test]
    async fn cache_lock_wait_runs_off_the_async_worker() {
        let root = tempfile::tempdir().unwrap(); let data = tempfile::tempdir().unwrap();
        let runtime = icon_runtime(data.path());
        std::fs::write(root.path().join("logo.png"), png(40, 20, 1)).unwrap();
        let dir = data.path().join("project-icons");
        // Another holder owns the cache's blocking file lock for up to 3 s.
        let (held, holding) = std::sync::mpsc::channel(); let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = { let dir = dir.clone(); std::thread::spawn(move || cache::locked(&dir, || {
            held.send(()).unwrap();
            let _ = released.recv_timeout(std::time::Duration::from_secs(3));
        })) };
        holding.recv().unwrap();
        let lookup = { let (project, data, runtime) = (project(root.path()), data.path().to_owned(), runtime.clone());
            tokio::spawn(async move { project_icon(project, &data, &runtime).await }) };
        // This test runtime has one worker. A lock wait taken on it would stall
        // this short timer until the holder gives up.
        let started = std::time::Instant::now();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "icon cache lock wait blocked the async worker");
        assert!(!lookup.is_finished(), "the lookup is still waiting for the cache lock");
        release.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(lookup.await.unwrap().unwrap().path, "logo.png");
    }
    #[test]
    fn unsafe_svg_and_oversized_dimensions_are_rejected() {
        for source in [b"<svg><script/></svg>".as_slice(), b"<svg><image href=\"file:///secret\"/></svg>", b"<svg onload=\"x\"/>", b"<svg width=\"5000\" height=\"5000\"/>"] { assert!(thumbnails("logo.svg".into(), source).is_none()); }
        assert!(thumbnails("logo.png".into(), &png(4097, 1, 1)).is_none());
        assert!(thumbnails("logo.png".into(), b"\x89PNG\r\n\x1a\n").is_none());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod remote_change_tests {
    use super::*;
    use noli_core::{CommandId, DecidedEvent, ProjectId, ForgeRemoteDirection};
    use tokio_util::sync::CancellationToken;

    fn expire(data: &Path) {
        for entry in std::fs::read_dir(data.join("project-icons/records"))
            .unwrap()
            .flatten()
        {
            if !entry.file_name().to_string_lossy().starts_with("remote-") {
                continue;
            }
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(entry.path()).unwrap()).unwrap();
            value["checked_ms"] = serde_json::json!(0);
            std::fs::write(entry.path(), serde_json::to_vec(&value).unwrap()).unwrap();
        }
    }

    #[tokio::test]
    async fn native_gitlab_avatar_cache_change_removal_disconnect_and_local_precedence() {
        let root = tempfile::tempdir().unwrap(); let data = tempfile::tempdir().unwrap();
        let provider = crate::runtime::settlement_smoke_tests::NativeProvider::start(data.path().into(), noli_ui_api::ForgeKind::Gitlab).await;
        let runtime = icon_runtime(data.path());
        let web = format!("{}/test/repo", provider.origin.web_base);
        for args in [vec!["init", "--initial-branch=main"], vec!["remote", "add", "origin", &web]] {
            assert!(std::process::Command::new("git").args(args).current_dir(root.path()).status().unwrap().success());
        }
        runtime.register_forge_ca_policy(provider.pem.as_bytes()).unwrap();
        runtime.configure_forge_origin(&provider.origin).unwrap();
        let id = ProjectId::generate();
        runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id:id.clone(),name:"Native avatar".into(),path:root.path().to_string_lossy().into_owned(),is_git:true,default_branch:None,
        }],vec![]).unwrap();
        let account = runtime.forge_accounts().connect_token(&provider.origin.id,zeroize::Zeroizing::new("cutover-test-token".into()),
            noli_ui_api::ForgeCredentialScope::ThisMachine,&CancellationToken::new()).await.unwrap();
        let mut identity = runtime.discover_forge_repository(id.as_str(),root.path().to_str().unwrap()).await.unwrap().unwrap();
        let repository = runtime.resolve_forge_identity_for_account(id.as_str(),ForgeRemoteDirection::Fetch,&mut identity,&account.id,&CancellationToken::new()).await.unwrap();
        runtime.forge_accounts().bind_repository(&repository.repository,&account.id).unwrap();
        let project = runtime.reconcile_project(id.as_str(),true).await.unwrap();
        let red = b"<svg width=\"20\" height=\"10\"><rect width=\"20\" height=\"10\" fill=\"red\"/></svg>";
        let blue = b"<svg width=\"20\" height=\"10\"><rect width=\"20\" height=\"10\" fill=\"blue\"/></svg>";
        std::fs::write(data.path().join("avatar.svg"),red).unwrap();
        let first = project_icon(project.clone(),data.path(),&runtime).await.unwrap();
        assert_eq!(first.source_hash,cache::hash(red));
        let calls = || std::fs::read_to_string(data.path().join("provider-calls")).unwrap().lines().filter(|line|line.ends_with("/avatar")).count();
        let first_calls = calls();
        assert_eq!(
            project_icon(project.clone(), data.path(), &runtime).await,
            Some(first.clone())
        );
        assert_eq!(
            calls(),
            first_calls,
            "fresh avatar cache does not request image bytes again"
        );
        std::fs::write(data.path().join("avatar.svg"), blue).unwrap();
        expire(data.path());
        let second = project_icon(project.clone(), data.path(), &runtime)
            .await
            .unwrap();
        assert_ne!(first.source_hash, second.source_hash);
        let png = data.path().join("project-icons/png");
        assert!(!png.join(format!("{}.png", first.variants[0].hash)).exists());
        std::fs::remove_file(data.path().join("avatar.svg")).unwrap();
        expire(data.path());
        assert_eq!(
            project_icon(project.clone(), data.path(), &runtime).await,
            None
        );
        assert_eq!(std::fs::read_dir(&png).unwrap().count(), 0);
        std::fs::write(data.path().join("avatar.svg"), red).unwrap();
        expire(data.path());
        assert!(
            project_icon(project.clone(), data.path(), &runtime)
                .await
                .is_some()
        );
        let trace = std::fs::read_to_string(data.path().join("provider-calls")).unwrap();
        assert!(!trace.contains("/private-avatar"),"provider-returned avatar URL is never a fallback network target");
        runtime.forge_accounts().logout(&account.id).await.unwrap();
        assert_eq!(project_icon(project.clone(),data.path(),&runtime).await,None,"disconnected actor cannot read private cache");
        std::fs::write(root.path().join("logo.svg"),red).unwrap();
        assert_eq!(project_icon(project,data.path(),&runtime).await.unwrap().path,"logo.svg");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod persistence_tests {
    use super::*;
    #[test]
    fn validates_real_png_dimensions_and_reclaims_unregistered_cache() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("project-icons");
        let mut asset =
            thumbnails("logo.svg".into(), b"<svg width=\"20\" height=\"10\"/>").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(
                asset.variants[1]
                    .data_url
                    .strip_prefix("data:image/png;base64,")
                    .unwrap(),
            )
            .unwrap();
        asset.variants[0].data_url = asset.variants[1].data_url.clone();
        asset.variants[0].hash = cache::hash(&bytes);
        assert!(!cache::validate(&asset), "correct PNG hashes do not excuse wrong dimensions");
        let asset = thumbnails("logo.svg".into(), b"<svg width=\"20\" height=\"10\"/>").unwrap();
        assert!(cache::locked(&dir, || cache::store(&dir, "local-obsolete", Some(&asset))).unwrap());
        assert!(std::fs::read_dir(dir.join("png")).unwrap().count() > 0);
        cleanup(data.path(), &[]);
        assert_eq!(std::fs::read_dir(dir.join("records")).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(dir.join("png")).unwrap().count(), 0);
    }
}
