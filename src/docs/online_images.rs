use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io::Cursor,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use futures_channel::oneshot;
use gpui::{
    App, AppContext as _, Entity, EntityId, Global, Image, ImageAssetLoader, ImageCacheError,
    ImageContent, ImageFormat as GpuiImageFormat, ImageSource, ParsedSvg, RenderImage,
    SharedString, SvgRenderer, WeakEntity, Window,
};
use gpui_component::text::data_url_image;
use image::{
    DynamicImage, Frame, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType,
};
use ureq::{
    Body,
    http::{Response, StatusCode, header},
};
use url::Url;

use crate::{
    doc_graphics::{DocumentFonts, SvgCopySource},
    image_viewer,
    network::{self, Client},
    repository::{
        canonical_local_file,
        resources::{RemoteResources, read_local_resource},
    },
    resource_cache::{
        ResourceCache, SourceKey,
        http::{self, HttpVersion},
    },
};

use super::{Destination, destination, link_destination};

const MAX_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PIXELS: u64 = 24_000_000;
const MAX_RENDER_DIMENSION: u32 = 1720;
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
const MAX_CONCURRENT_FILE_LOADS: usize = 4;
const MAX_CONCURRENT_SSH_LOADS: usize = 2;
const MAX_DOCUMENT_SSH_IMAGES: usize = 128;
const MAX_DOCUMENT_SSH_BYTES: usize = 32 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 5;
const IMAGE_ACCEPT: &str = "image/*";

type LoadedImage = std::result::Result<ImageContent, ImageCacheError>;

#[derive(Clone, PartialEq, Eq, Hash)]
enum ImageRequest {
    Online { url: Url, original: bool },
    Local(PathBuf, Option<PathBuf>),
    Remote { connection: usize, path: PathBuf },
    Embedded(SharedString),
}

#[derive(Clone)]
pub(crate) struct DocumentImages {
    pub root: PathBuf,
    pub document: PathBuf,
    pub remote: Option<RemoteResources>,
    pub allow_embedded: bool,
    pub confined: bool,
    pub display: Entity<DisplayedImages>,
}

impl DocumentImages {
    pub(crate) fn source(&self, uri: &SharedString, block: Option<usize>) -> Option<ImageSource> {
        let request = self.request(uri, false)?;
        Some(request_source(
            request,
            self.remote.clone(),
            self.display.clone(),
            block,
            false,
        ))
    }

    pub(crate) fn can_preview(&self, uri: &SharedString) -> bool {
        self.request(uri, true).is_some()
    }

    pub(crate) fn svg_copy_source(&self, uri: &SharedString, cx: &App) -> Option<SvgCopySource> {
        let display = self.display.read(cx);
        for original in [false, true] {
            if let Some(request) = self.request(uri, original)
                && let Some(cached) = display.results.get(&request)
                && let Ok(ImageContent::Svg(parsed, _)) = &cached.result
                && let Some(raw_svg) = &cached.raw_svg
            {
                return Some(SvgCopySource {
                    parsed: Some(parsed.clone()),
                    raw_svg: raw_svg.clone(),
                    png_background: None,
                    png_padding: 0.,
                });
            }
        }
        if is_data_url(uri)
            && let Some(image) = data_url_image(uri)
            && image.format() == GpuiImageFormat::Svg
            && let Ok(text) = std::str::from_utf8(image.bytes())
        {
            return Some(SvgCopySource {
                parsed: None,
                raw_svg: Arc::from(text),
                png_background: None,
                png_padding: 0.,
            });
        }
        None
    }

    pub(crate) fn preview_source(&self, uri: &SharedString, cx: &mut App) -> Option<ImageSource> {
        let request = self.request(uri, true)?;
        let display = if matches!(request, ImageRequest::Online { .. }) {
            if let Some(cached) = self
                .display
                .read(cx)
                .results
                .get(&self.request(uri, false)?)
                && cached.matches_fonts(&DocumentFonts::from_theme(cx))
                && let Ok(ImageContent::Svg(svg, _)) = &cached.result
            {
                return Some(online_svg(svg.clone(), true).into());
            }
            DisplayedImages::new(cx)
        } else {
            if let Some(cached) = self.display.read(cx).results.get(&request)
                && cached.matches_fonts(&DocumentFonts::from_theme(cx))
                && let Ok(image) = &cached.result
            {
                return Some(match image {
                    ImageContent::Raster(image) => ImageSource::Render(image.clone()),
                    ImageContent::Svg(..) => image.clone().into(),
                });
            }
            self.display.clone()
        };
        Some(request_source(
            request,
            self.remote.clone(),
            display,
            None,
            true,
        ))
    }

    fn request(&self, uri: &SharedString, original: bool) -> Option<ImageRequest> {
        Some(if let Some(url) = image_url(uri) {
            ImageRequest::Online { url, original }
        } else if is_data_url(uri) {
            if !self.allow_embedded && !(original && is_inline_svg_data_url(uri)) {
                return None;
            }
            ImageRequest::Embedded(uri.clone())
        } else {
            let repo_first = (self.remote.is_some() || !self.document.is_absolute())
                .then(|| destination(&self.document, uri))
                .flatten()
                .filter(|dest| match dest {
                    Destination::Local { path, .. } => {
                        self.remote.is_some() || self.root.join(path).exists()
                    }
                    Destination::External(_) => false,
                });
            let Destination::Local { path, .. } =
                repo_first.or_else(|| link_destination(&self.document, uri))?
            else {
                return None;
            };
            if let Some(remote) = &self.remote {
                if path.is_absolute() {
                    return None;
                }
                image_viewer::format(&path)?;
                ImageRequest::Remote {
                    connection: remote.ssh.connection_id(),
                    path,
                }
            } else {
                let is_abs = path.is_absolute();
                let resolved = if is_abs { path } else { self.root.join(path) };
                let confined_root = (self.confined && !is_abs).then(|| self.root.clone());
                ImageRequest::Local(resolved, confined_root)
            }
        })
    }
}

pub(crate) fn is_data_url(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

fn is_inline_svg_data_url(uri: &str) -> bool {
    const PREFIX: &str = "data:image/svg+xml,";
    uri.get(..PREFIX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(PREFIX))
}

fn image_url(uri: &str) -> Option<Url> {
    let mut url = Url::parse(uri).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

fn request_source(
    request: ImageRequest,
    remote: Option<RemoteResources>,
    display: Entity<DisplayedImages>,
    block: Option<usize>,
    preview: bool,
) -> ImageSource {
    ImageSource::deferred_content(move |visible, window, cx| {
        use_image(
            &request,
            remote.as_ref(),
            &display,
            block,
            visible || preview,
            window,
            cx,
        )
    })
}

// Decoded rasters and SVG trees are owned by the open reader. The
// shared cache stores the original image files, including across app launches.
#[derive(Default)]
pub(crate) struct DisplayedImages {
    results: HashMap<ImageRequest, DisplayedImage>,
    blocks: RefCell<HashMap<ImageRequest, HashSet<usize>>>,
    changed: HashSet<usize>,
    ssh_images: usize,
    ssh_bytes: usize,
    ssh_paused: Arc<AtomicBool>,
}

struct DisplayedImage {
    result: LoadedImage,
    raw_svg: Option<Arc<str>>,
    completed: Instant,
    fonts: Option<DocumentFonts>,
}

impl DisplayedImage {
    fn matches_fonts(&self, fonts: &DocumentFonts) -> bool {
        self.fonts.as_ref().is_none_or(|previous| previous == fonts)
    }
}

impl DisplayedImages {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            cx.on_release(|images: &mut Self, cx| {
                images.pause_ssh(true);
                let images = std::mem::take(&mut images.results);
                cx.defer(move |cx| {
                    for cached in images.into_values() {
                        if let Ok(ImageContent::Raster(image)) = cached.result
                            && Arc::strong_count(&image) == 1
                        {
                            cx.drop_image(image, None);
                        }
                    }
                });
            })
            .detach();
            Self::default()
        })
    }
    pub(super) fn pause_ssh(&self, paused: bool) {
        self.ssh_paused.store(paused, Ordering::Release);
    }
    fn can_load_ssh_image(&self) -> bool {
        self.ssh_images < MAX_DOCUMENT_SSH_IMAGES && self.ssh_bytes < MAX_DOCUMENT_SSH_BYTES
    }

    fn record_ssh_image(&mut self, bytes: usize) -> Result<(), ImageCacheError> {
        if !self.can_load_ssh_image() || bytes > MAX_DOCUMENT_SSH_BYTES - self.ssh_bytes {
            self.ssh_bytes = MAX_DOCUMENT_SSH_BYTES;
            return Err(ssh_budget_error());
        }
        self.ssh_images += 1;
        self.ssh_bytes += bytes;
        Ok(())
    }

    pub(crate) fn take_changed_blocks(&mut self) -> HashSet<usize> {
        std::mem::take(&mut self.changed)
    }

    pub(super) fn clear_block_tracking(&mut self) {
        self.blocks.get_mut().clear();
        self.changed.clear();
    }
}

fn ssh_budget_error() -> ImageCacheError {
    ImageCacheError::Asset("Document SSH image budget exceeded".into())
}

struct OnlineImages {
    pending: Rc<RefCell<PendingImages>>,
    cache: Option<ResourceCache>,
    client: Arc<Client>,
}

impl Global for OnlineImages {}

impl Default for OnlineImages {
    fn default() -> Self {
        Self {
            pending: Rc::default(),
            cache: ResourceCache::for_desktop(),
            client: Arc::new(Client::public()),
        }
    }
}

#[derive(Default)]
struct PendingImages {
    loads: HashMap<ImageRequest, PendingImage>,
    waiting_views: HashSet<EntityId>,
    ssh_checks: HashMap<usize, Vec<(PathBuf, oneshot::Sender<CachedImageCheck>)>>,
}

type ImageInterest = Arc<Mutex<HashMap<EntityId, Weak<AtomicBool>>>>;

#[derive(Default)]
struct PendingImage {
    views: HashMap<EntityId, WeakEntity<DisplayedImages>>,
    interest: ImageInterest,
}

impl PendingImage {
    fn add_view(
        &mut self,
        view: EntityId,
        display: &Entity<DisplayedImages>,
        paused: &Arc<AtomicBool>,
    ) {
        self.views.insert(view, display.downgrade());
        self.interest
            .lock()
            .unwrap()
            .insert(view, Arc::downgrade(paused));
    }
}

type CachedImageCheck = Option<Result<Vec<u8>>>;

fn queue_ssh_check(
    pending: &Rc<RefCell<PendingImages>>,
    path: PathBuf,
    remote: RemoteResources,
    cache: ResourceCache,
    cx: &mut App,
) -> oneshot::Receiver<CachedImageCheck> {
    let connection = remote.ssh.connection_id();
    let (send, result) = oneshot::channel();
    let schedule = {
        let mut pending = pending.borrow_mut();
        let checks = pending.ssh_checks.entry(connection).or_default();
        checks.push((path, send));
        checks.len() == 1
    };
    if schedule {
        let pending = Rc::clone(pending);
        // Collect visible image requests from this draw without waiting for a timer.
        cx.defer(move |cx| {
            let (paths, replies): (Vec<_>, Vec<_>) = pending
                .borrow_mut()
                .ssh_checks
                .remove(&connection)
                .unwrap_or_default()
                .into_iter()
                .unzip();
            cx.spawn(async move |_| {
                let results =
                    blocking::unblock(move || remote.check_cached_assets(&paths, &cache)).await;
                for (reply, result) in replies.into_iter().zip(results) {
                    let _ = reply.send(result);
                }
            })
            .detach();
        });
    }
    result
}

fn use_image(
    request: &ImageRequest,
    remote: Option<&RemoteResources>,
    display: &Entity<DisplayedImages>,
    block: Option<usize>,
    visible: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<LoadedImage> {
    let fonts = DocumentFonts::from_theme(cx);
    let displayed = display.read(cx);
    let cached = displayed.results.get(request);
    if let Some(block) = block
        && cached.is_none_or(|image| image.result.is_err() || image.fonts.is_some())
    {
        displayed
            .blocks
            .borrow_mut()
            .entry(request.clone())
            .or_default()
            .insert(block);
    }
    if let Some(cached) = cached
        && (!visible
            || (cached.matches_fonts(&fonts)
                && (cached.result.is_ok() || cached.completed.elapsed() < RETRY_DELAY)))
    {
        return Some(cached.result.clone());
    }
    let previous = cached
        .and_then(|cached| cached.result.as_ref().ok())
        .cloned()
        .map(Ok);

    if matches!(request, ImageRequest::Remote { .. }) {
        if displayed.ssh_paused.load(Ordering::Acquire) {
            return previous;
        }
        if previous.is_none() && !displayed.can_load_ssh_image() {
            return Some(Err(ssh_budget_error()));
        }
    }

    if !visible {
        return None;
    }
    let paused = displayed.ssh_paused.clone();
    if !cx.has_global::<OnlineImages>() {
        cx.set_global(OnlineImages::default());
    }
    let online = cx.global::<OnlineImages>();
    let pending = Rc::clone(&online.pending);
    let view = window.current_view();
    let mut state = pending.borrow_mut();
    if let Some(load) = state.loads.get_mut(request) {
        load.add_view(view, display, &paused);
        return previous;
    }

    // Wake visible readers when a slot opens, without queuing closed documents.
    if !has_capacity(request, state.loads.keys()) {
        state.waiting_views.insert(view);
        return previous;
    }
    let mut load = PendingImage::default();
    load.add_view(view, display, &paused);
    let interest = load.interest.clone();
    state.loads.insert(request.clone(), load);
    drop(state);

    let cache = online.cache.clone();
    let client = online.client.clone();
    let svg = fonts.svg_renderer(cx);
    let remote = remote.cloned();
    let ssh_check =
        match (request, &remote, &cache) {
            (ImageRequest::Remote { path, .. }, Some(remote), Some(cache)) => Some(
                queue_ssh_check(&pending, path.clone(), remote.clone(), cache.clone(), cx),
            ),
            _ => None,
        };
    let request = request.clone();
    let load = request.clone();
    cx.spawn(async move |cx| {
        let fetched = if let ImageRequest::Embedded(uri) = load {
            Some(
                cx.background_executor()
                    .spawn(async move {
                        let image = data_url_image(&uri).context("Invalid embedded image")?;
                        let (content, raw_svg) = if image.format() == GpuiImageFormat::Svg {
                            let text =
                                std::str::from_utf8(image.bytes()).map_err(anyhow::Error::from)?;
                            let parsed = svg.parse_standalone_svg(text)?;
                            (online_svg(Arc::new(parsed), true), Some(Arc::from(text)))
                        } else {
                            decode_known_format(&image, &svg)?
                        };
                        Ok((content, raw_svg, None))
                    })
                    .await,
            )
        } else {
            let checked = match ssh_check {
                Some(check) => check.await.ok().flatten(),
                None => None,
            };
            blocking::unblock(move || -> Result<Option<_>, ImageCacheError> {
                let mut ssh_bytes = None;
                let (image, raw_svg) = match load {
                    ImageRequest::Online { url, original } => {
                        load_image(&url, cache.as_ref(), &client, &svg, original)?
                    }
                    ImageRequest::Local(path, root) => {
                        let path = canonical_local_file(&path)?;
                        if let Some(root) = root {
                            path.strip_prefix(root.canonicalize()?)
                                .map_err(anyhow::Error::from)?;
                        }
                        let bytes = read_local_resource(&path, true, cache.as_ref())?;
                        if image::guess_format(&bytes).is_ok() {
                            (
                                ImageContent::Raster(ImageAssetLoader::decode(&bytes, &svg)?),
                                None,
                            )
                        } else {
                            let raw = std::str::from_utf8(&bytes).ok().map(Arc::<str>::from);
                            (
                                ImageContent::svg(Arc::new(
                                    svg.parse_svg(&bytes).map_err(anyhow::Error::from)?,
                                )),
                                raw,
                            )
                        }
                    }
                    ImageRequest::Remote { path, .. } => {
                        let format =
                            image_viewer::format(&path).context("Unsupported image format")?;
                        let remote = remote.as_ref().context("Missing SSH image session")?;
                        let wanted = || {
                            interest.lock().unwrap().values().any(|flag| {
                                flag.upgrade()
                                    .is_some_and(|paused| !paused.load(Ordering::Acquire))
                            })
                        };
                        if !wanted() {
                            return Ok(None);
                        }
                        let bytes = match checked {
                            Some(bytes) => Some(bytes?),
                            None => remote.read_while(&path, true, cache.as_ref(), &wanted)?,
                        };
                        let Some(bytes) = bytes else { return Ok(None) };
                        ssh_bytes = Some(bytes.len());
                        decode_known_format(&Image::from_bytes(format, bytes), &svg)?
                    }
                    ImageRequest::Embedded(_) => unreachable!(),
                };
                Ok(Some((image, raw_svg, ssh_bytes)))
            })
            .await
            .transpose()
        };
        cx.update(|cx| {
            let mut pending = pending.borrow_mut();
            let views = pending
                .loads
                .remove(&request)
                .expect("Expected an in-flight image request")
                .views;
            let now = Instant::now();
            let mut displayed = false;
            for (view, display) in views {
                if let Some(display) = display.upgrade()
                    && let Some(fetched) = &fetched
                {
                    displayed = true;
                    display.update(cx, |images, cx| {
                        let cached = images.results.get(&request);
                        let was_loaded = cached.is_some_and(|image| image.result.is_ok());
                        if was_loaded && cached.is_some_and(|image| image.matches_fonts(&fonts)) {
                            return;
                        }
                        let (result, raw_svg) = match fetched.clone() {
                            Ok((image, raw_svg, ssh_bytes)) => {
                                if let Some(bytes) = ssh_bytes
                                    && !was_loaded
                                    && let Err(err) = images.record_ssh_image(bytes)
                                {
                                    (Err(err), None)
                                } else {
                                    (Ok(image), raw_svg)
                                }
                            }
                            Err(err) => (Err(err), None),
                        };
                        let fonts =
                            matches!(&result, Ok(ImageContent::Svg(svg, _)) if svg.has_text())
                                .then(|| fonts.clone());
                        images.results.insert(
                            request.clone(),
                            DisplayedImage {
                                result,
                                raw_svg,
                                completed: now,
                                fonts,
                            },
                        );
                        if let Some(blocks) = images.blocks.get_mut().get(&request) {
                            images.changed.extend(blocks);
                            cx.notify();
                        }
                    });
                    cx.notify(view);
                }
            }
            if !displayed && let Some(Ok((ImageContent::Raster(image), _, _))) = fetched {
                cx.drop_image(image, None);
            }
            for view in pending.waiting_views.drain() {
                cx.notify(view);
            }
        });
    })
    .detach();
    previous
}

fn has_capacity<'a>(
    request: &ImageRequest,
    active: impl Iterator<Item = &'a ImageRequest>,
) -> bool {
    match request {
        ImageRequest::Online { .. } => {
            active.filter(|key| matches!(key, ImageRequest::Online { .. })).count()
                < MAX_CONCURRENT_DOWNLOADS
        }
        ImageRequest::Remote { connection, .. } => {
            active.filter(|key| matches!(key, ImageRequest::Remote { connection: other, .. } if other == connection)).count()
                < MAX_CONCURRENT_SSH_LOADS
        }
        ImageRequest::Local(..) | ImageRequest::Embedded(_) => {
            active.filter(|key| matches!(key, ImageRequest::Local(..) | ImageRequest::Embedded(_))).count()
                < MAX_CONCURRENT_FILE_LOADS
        }
    }
}

fn load_image(
    url: &Url,
    cache: Option<&ResourceCache>,
    client: &Client,
    svg: &SvgRenderer,
    original: bool,
) -> Result<(ImageContent, Option<Arc<str>>)> {
    let downloaded = download(url.clone(), client, MAX_DOWNLOAD_BYTES, cache)?;
    let image = decode(&downloaded.bytes, svg, original)?;
    if let (Some(cache), Some((key, version))) = (cache, downloaded.index) {
        let _ = cache.store(key, &version, &downloaded.bytes);
    }
    Ok(image)
}

struct DownloadedImage {
    bytes: Vec<u8>,
    index: Option<(SourceKey, HttpVersion)>,
}

fn image_key(url: &Url) -> SourceKey {
    SourceKey::new(
        "http",
        &[
            url.as_str().as_bytes(),
            IMAGE_ACCEPT.as_bytes(),
            http::ACCEPT_ENCODING.as_bytes(),
        ],
    )
}

fn download(
    mut url: Url,
    client: &Client,
    max_bytes: u64,
    mut cache: Option<&ResourceCache>,
) -> Result<DownloadedImage> {
    let started = Instant::now();
    for hop in 0..=MAX_REDIRECTS {
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none(),
            "invalid online image URL"
        );
        let key = image_key(&url);
        let mut cached = cache.and_then(|cache| cache.source::<HttpVersion>(key));
        if let (Some(cache), Some(entry)) = (cache, &cached)
            && entry.version.fresh()
        {
            if let Some(bytes) = cache.read_content(&entry.hash, max_bytes) {
                return Ok(DownloadedImage { bytes, index: None });
            }
            cached = None;
        }

        let response = loop {
            let remaining = REQUEST_TIMEOUT
                .checked_sub(started.elapsed())
                .context("online image request timed out")?;
            let mut request = ureq::http::Request::get(url.as_str())
                .header(header::ACCEPT, IMAGE_ACCEPT)
                .header(header::ACCEPT_ENCODING, http::ACCEPT_ENCODING);
            if let Some(entry) = &cached {
                let version = &entry.version;
                if let Some(etag) = &version.etag {
                    request = request.header(header::IF_NONE_MATCH, etag.as_str());
                } else if let Some(modified) = &version.last_modified {
                    request = request.header(header::IF_MODIFIED_SINCE, modified.as_str());
                }
            }
            let request_started = Instant::now();
            let response = client.send(request.body(())?, remaining)?;
            if response.status() != StatusCode::NOT_MODIFIED {
                break (response, request_started.elapsed());
            }

            let (Some(cache), Some(entry)) = (cache, cached.take()) else {
                anyhow::bail!("Unexpected HTTP not-modified response");
            };
            ensure!(
                entry.version.can_validate(),
                "Unexpected HTTP not-modified response"
            );
            let version = HttpVersion::from_headers(
                response.headers(),
                Some(&entry.version),
                request_started.elapsed(),
            );
            if version.is_none() {
                cache.forget(key);
            }
            if let Some(bytes) = cache.read_content(&entry.hash, max_bytes) {
                return Ok(DownloadedImage {
                    bytes,
                    index: version.map(|version| (key, version)),
                });
            }
            // The content may have been evicted while the request was in flight.
        };
        let (response, request_time) = response;

        if let Some(location) = network::redirect(&response) {
            ensure!(hop < MAX_REDIRECTS, "too many online image redirects");
            if let Some(previous_cache) = cache {
                previous_cache.forget(key);
                if http::no_store(response.headers()) {
                    cache = None;
                }
            }
            let next = url.join(location.to_str()?)?;
            ensure!(
                url.scheme() != "https" || next.scheme() == "https",
                "insecure image redirect"
            );
            url = next;
            url.set_fragment(None);
            continue;
        }

        let index = cache.and_then(|cache| {
            let version = (response.status() == StatusCode::OK)
                .then(|| HttpVersion::from_headers(response.headers(), None, request_time))
                .flatten();
            if version.is_none() {
                cache.forget(key);
            }
            version.map(|version| (key, version))
        });
        return Ok(DownloadedImage {
            bytes: read_body(response, max_bytes)?,
            index,
        });
    }
    unreachable!("the redirect limit is checked before following a redirect");
}

fn read_body(mut response: Response<Body>, max_bytes: u64) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "image HTTP status {}",
        response.status()
    );
    ensure!(
        response
            .body()
            .content_length()
            .is_none_or(|length| length <= max_bytes),
        "online image is too large"
    );
    Ok(response
        .body_mut()
        .with_config()
        .limit(max_bytes)
        .read_to_vec()?)
}

fn decode_known_format(
    image: &Image,
    svg: &SvgRenderer,
) -> Result<(ImageContent, Option<Arc<str>>)> {
    if image.format() == GpuiImageFormat::Svg {
        let raw = std::str::from_utf8(image.bytes())
            .ok()
            .map(Arc::<str>::from);
        Ok((
            ImageContent::svg(Arc::new(svg.parse_svg(image.bytes())?)),
            raw,
        ))
    } else {
        Ok((
            ImageContent::Raster(image.to_image_data(svg.clone())?),
            None,
        ))
    }
}

fn online_svg(svg: Arc<ParsedSvg>, original: bool) -> ImageContent {
    let max = if original { 4096 } else { MAX_RENDER_DIMENSION };
    let dimensions = svg.size();
    let scale = (max as f32 / f32::from(dimensions.width.max(dimensions.height))).min(1.);
    ImageContent::Svg(svg, dimensions.map(|extent| extent * scale))
}

fn decode(
    bytes: &[u8],
    svg: &SvgRenderer,
    original: bool,
) -> Result<(ImageContent, Option<Arc<str>>)> {
    let Ok(format) = image::guess_format(bytes) else {
        let text = str::from_utf8(bytes)?;
        let parsed = svg.parse_standalone_svg(text)?;
        return Ok((
            online_svg(Arc::new(parsed), original),
            Some(Arc::from(text)),
        ));
    };
    ensure!(
        matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
        ),
        "unsupported online image format"
    );

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);

    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "online image has too many pixels"
    );
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let mut image = if !original && width.max(height) > MAX_RENDER_DIMENSION {
        image
            .resize(
                MAX_RENDER_DIMENSION,
                MAX_RENDER_DIMENSION,
                FilterType::Triangle,
            )
            .into_rgba8()
    } else {
        image.into_rgba8()
    };
    for pixel in image.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok((
        ImageContent::Raster(Arc::new(RenderImage::new([Frame::new(image)]))),
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::is_public;
    use gpui::{Context, Render, TestApp, img};
    use image::{Rgba, RgbaImage};
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use ureq::{Agent, SendBody, http::Request, middleware::MiddlewareNext};

    #[test]
    fn decodes_online_formats_from_bytes() -> Result<()> {
        let svg = SvgRenderer::new(Arc::new(()));
        let raster =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 4, Rgba([230, 20, 60, 255])));
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Gif,
        ] {
            let mut bytes = Cursor::new(Vec::new());
            raster.write_to(&mut bytes, format)?;
            let (ImageContent::Raster(image), raw_svg) = decode(bytes.get_ref(), &svg, false)?
            else {
                anyhow::bail!("expected a raster image");
            };
            assert!(raw_svg.is_none());
            assert_eq!(image.as_bytes(0).unwrap().len(), 8 * 4 * 4);
            assert!(
                image.as_bytes(0).unwrap()[2] > 200,
                "expected BGRA for {format:?}"
            );
        }

        let badge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="3440" height="4">
            <rect width="3440" height="4" fill="red"/>
        </svg>"#;
        for (original, width) in [(false, 1720.), (true, 3440.)] {
            let (ImageContent::Svg(parsed, layout), raw_svg) = decode(badge, &svg, original)?
            else {
                anyhow::bail!("expected a parsed SVG");
            };
            assert_eq!(raw_svg.as_deref(), std::str::from_utf8(badge).ok());
            assert_eq!(f32::from(parsed.size().width), 3440.);
            assert_eq!(f32::from(layout.width), width);
        }
        let raster = DynamicImage::ImageRgba8(RgbaImage::new(2048, 32));
        let mut bytes = Cursor::new(Vec::new());
        raster.write_to(&mut bytes, ImageFormat::Png)?;
        for (original, width) in [(false, 1720), (true, 2048)] {
            let (ImageContent::Raster(image), _) = decode(bytes.get_ref(), &svg, original)? else {
                anyhow::bail!("expected a raster image");
            };
            assert_eq!(image.size(0).width.0, width);
        }
        assert!(decode(b"<html>not an image</html>", &svg, false).is_err());
        Ok(())
    }

    #[test]
    fn svg_skips_image_references() -> Result<()> {
        let file = tempfile::Builder::new().suffix(".png").tempfile()?;
        RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255])).save(file.path())?;
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2">
                <image width="2" height="2" href="{}"/>
            </svg>"#,
            file.path().display()
        );
        let renderer = SvgRenderer::new(Arc::new(()));
        let (ImageContent::Svg(parsed, _), raw_svg) = decode(svg.as_bytes(), &renderer, false)?
        else {
            anyhow::bail!("expected a parsed SVG");
        };
        assert_eq!(raw_svg.as_deref(), Some(svg.as_str()));
        let dimension = gpui::DevicePixels(2);
        let image = renderer.render_parsed(
            &parsed,
            gpui::SvgSize::ExactSize(gpui::size(dimension, dimension)),
        )?;
        assert_eq!(image.as_bytes(0).unwrap(), &[0; 16]);
        Ok(())
    }

    #[test]
    fn download_resolves_redirects_and_bounds_response() -> Result<()> {
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let client = Client::mock(
            Agent::config_builder()
                .middleware(move |req: Request<SendBody>, _: MiddlewareNext| {
                    request_count.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(req.headers()[header::ACCEPT], "image/*");
                    let response = match req.uri().path() {
                        "/redirect" => Response::builder()
                            .status(302)
                            .header(header::LOCATION, "https://example.com/image?variant=1")
                            .body(Body::builder().data(Vec::new())),
                        "/downgrade" => Response::builder()
                            .status(302)
                            .header(header::LOCATION, "http://example.com/image")
                            .body(Body::builder().data(Vec::new())),
                        "/image" => {
                            assert_eq!(req.uri().query(), Some("variant=1"));
                            Response::builder().body(Body::builder().data(vec![1, 2, 3, 4]))
                        }
                        _ => panic!("unexpected request"),
                    };
                    Ok(response.unwrap())
                })
                .build()
                .new_agent(),
        );
        let redirect = Url::parse("http://example.com/redirect")?;
        assert_eq!(
            download(redirect.clone(), &client, 4, None)?.bytes,
            vec![1, 2, 3, 4]
        );
        assert!(download(redirect, &client, 3, None).is_err());
        assert!(
            download(
                Url::parse("https://example.com/downgrade")?,
                &client,
                4,
                None
            )
            .is_err()
        );
        assert!(
            download(
                Url::parse("https://user:pass@example.com/image")?,
                &client,
                4,
                None,
            )
            .is_err()
        );
        assert_eq!(requests.load(Ordering::Relaxed), 5);
        Ok(())
    }

    #[test]
    fn rejects_non_public_connection_addresses() {
        for address in [
            "0.0.0.0",
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "2002:7f00:1::",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        for address in ["1.1.1.1", "2606:4700::1111"] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn https_cache_revalidates_and_shares_contents_with_local_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = ResourceCache::new(directory.path().to_owned());
        let calls = Arc::new(AtomicUsize::new(0));
        let request_count = calls.clone();
        let client = Client::mock(
            Agent::config_builder()
                .middleware(move |req: Request<SendBody>, _: MiddlewareNext| {
                    request_count.fetch_add(1, Ordering::Relaxed);
                    let mut response =
                        Response::builder().header(header::VARY, "Accept, Accept-Encoding");
                    let bytes = match req.uri().path() {
                        "/private" => {
                            response = response.header(header::CACHE_CONTROL, "private, no-store");
                            test_svg()
                        }
                        "/vary" => {
                            response = response
                                .header(header::VARY, "*")
                                .header(header::CACHE_CONTROL, "max-age=600");
                            test_svg()
                        }
                        "/image" if req.headers().contains_key(header::IF_NONE_MATCH) => {
                            assert_eq!(req.headers()[header::IF_NONE_MATCH], "\"svg\"");
                            response = response
                                .status(304)
                                .header(header::CACHE_CONTROL, "max-age=600");
                            Vec::new()
                        }
                        "/image" => {
                            response = response
                                .header(header::ETAG, "\"svg\"")
                                .header(header::CACHE_CONTROL, "max-age=600")
                                .header(header::AGE, "600");
                            test_svg()
                        }
                        _ => panic!("unexpected request"),
                    };
                    Ok(response.body(Body::builder().data(bytes)).unwrap())
                })
                .build()
                .new_agent(),
        );
        let url = Url::parse("https://example.com/image")?;
        let svg = SvgRenderer::new(Arc::new(()));
        let local = directory.path().join("diagram.svg");
        fs::write(&local, test_svg())?;
        assert_eq!(read_local_resource(&local, true, Some(&cache))?, test_svg());

        let (first, first_raw) = load_image(&url, Some(&cache), &client, &svg, false)?;
        let reopened = ResourceCache::new(directory.path().to_owned());
        let (second, second_raw) = load_image(&url, Some(&reopened), &client, &svg, false)?;
        let (ImageContent::Svg(first, _), ImageContent::Svg(second, layout)) = (first, second)
        else {
            anyhow::bail!("expected two parsed SVG trees");
        };
        assert_eq!(first_raw.as_deref(), std::str::from_utf8(&test_svg()).ok());
        assert_eq!(second_raw.as_deref(), std::str::from_utf8(&test_svg()).ok());
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(layout, gpui::size(gpui::px(8.), gpui::px(4.)));
        load_image(&url, Some(&reopened), &client, &svg, false)?;
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(cache.count_contents(), 1);

        let cached = reopened.source::<HttpVersion>(image_key(&url)).unwrap();
        reopened.corrupt_content(&cached.hash)?;
        load_image(&url, Some(&reopened), &client, &svg, false)?;
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert_eq!(
            reopened
                .read_content(&cached.hash, MAX_DOWNLOAD_BYTES)
                .unwrap(),
            test_svg()
        );

        for path in ["private", "vary"] {
            let alternate = url.join(path)?;
            for _ in 0..2 {
                load_image(&alternate, Some(&reopened), &client, &svg, false)?;
            }
            assert!(
                reopened
                    .source::<HttpVersion>(image_key(&alternate))
                    .is_none()
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 7);
        Ok(())
    }

    fn test_svg() -> Vec<u8> {
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4">
            <rect width="8" height="4" fill="red"/>
        </svg>"#
            .to_vec()
    }

    #[test]
    fn image_source_shares_in_flight_requests_between_readers() -> Result<()> {
        struct Preview(ImageSource);
        impl Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
                use gpui::Styled as _;
                img(self.0.clone()).w(gpui::px(8.)).h(gpui::px(4.))
            }
        }

        let mut app = TestApp::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let request_count = calls.clone();
        let (release_response, response_gate) = async_channel::bounded(1);
        let client = Client::mock(
            Agent::config_builder()
                .middleware(move |_: Request<SendBody>, _: MiddlewareNext| {
                    if request_count.fetch_add(1, Ordering::Relaxed) == 0 {
                        response_gate.recv_blocking().unwrap();
                    }
                    Ok(Response::new(Body::builder().data(test_svg())))
                })
                .build()
                .new_agent(),
        );
        let directory = tempfile::tempdir()?;
        let (first_display, second_display) = app.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(OnlineImages {
                pending: Rc::default(),
                cache: Some(ResourceCache::new(directory.path().to_owned())),
                client: Arc::new(client),
            });
            (DisplayedImages::new(cx), DisplayedImages::new(cx))
        });

        let url = Url::parse("https://example.com/image")?;
        let source = |fragment: &str, display: &Entity<DisplayedImages>| {
            let url = image_url(&format!("{url}#{fragment}")).unwrap();
            request_source(
                ImageRequest::Online {
                    url,
                    original: false,
                },
                None,
                display.clone(),
                None,
                false,
            )
        };
        let mut first = app.open_window(|_, _| Preview(source("first", &first_display)));
        let mut second = app.open_window(|_, _| Preview(source("second", &second_display)));
        first.draw();
        second.draw();
        release_response.send_blocking(())?;

        let request = ImageRequest::Online {
            url,
            original: false,
        };
        let started = Instant::now();
        let loaded = loop {
            app.run_until_parked();
            if let Some(result) = app.read(|cx| {
                first_display
                    .read(cx)
                    .results
                    .get(&request)
                    .map(|image| image.result.clone())
            }) {
                break result?;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "image load timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        let second_image =
            app.read(|cx| second_display.read(cx).results[&request].result.clone())?;
        let (ImageContent::Svg(loaded, layout), ImageContent::Svg(second_image, _)) =
            (loaded, second_image)
        else {
            anyhow::bail!("expected a shared parsed SVG");
        };
        assert!(Arc::ptr_eq(&loaded, &second_image));
        first.draw();
        second.draw();
        assert_eq!(layout, gpui::size(gpui::px(8.), gpui::px(4.)));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[gpui::test]
    fn inline_svg_data_url_is_previewable_without_allow_embedded(cx: &mut gpui::TestAppContext) {
        let display = cx.update(DisplayedImages::new);
        let images = DocumentImages {
            root: PathBuf::from("/tmp/repo"),
            document: PathBuf::from("/tmp/repo/AGENTS.md"),
            remote: None,
            allow_embedded: false,
            confined: true,
            display,
        };
        let svg_uri: SharedString =
            "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%3E%3C%2Fsvg%3E".into();
        let png_uri: SharedString = "data:image/png;base64,AAAA".into();

        assert!(images.source(&svg_uri, None).is_none());
        assert!(images.can_preview(&svg_uri));
        assert!(!images.can_preview(&png_uri));
    }
}
