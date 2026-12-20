//! In-session HLS lookahead prefetch and single-flight deduplication.
use super::*;
use axum::body::Bytes;
use axum::http::HeaderValue;
use once_cell::sync::Lazy;
use std::{
    sync::atomic::AtomicU64,
    time::Instant,
};
use tokio::sync::{watch, Semaphore};

pub(super) const MAX_PREFETCH_SEGMENT: usize = 16 * 1024 * 1024;
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(super) const SESSION_PREFETCH_BUDGET: usize = 24 * 1024 * 1024;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) const SESSION_PREFETCH_BUDGET: usize = 48 * 1024 * 1024;
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(super) const GLOBAL_PREFETCH_BUDGET: usize = 48 * 1024 * 1024;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) const GLOBAL_PREFETCH_BUDGET: usize = 128 * 1024 * 1024;

const PREFETCH_TTL: Duration = Duration::from_secs(300);
const LOOKAHEAD_WINDOW: usize = 2;
const RENDITION_TTL: Duration = Duration::from_secs(20);
const PREFETCH_BODY_TIMEOUT: Duration = Duration::from_secs(30);
const INFLIGHT_JOIN_TIMEOUT: Duration = Duration::from_secs(10);

static LOOKAHEAD_TRANSFERS: Lazy<Arc<Semaphore>> = Lazy::new(|| Arc::new(Semaphore::new(2)));
static GLOBAL_PREFETCH_BYTES: AtomicUsize = AtomicUsize::new(0);
static NEXT_FLIGHT_ID: AtomicU64 = AtomicU64::new(1);
static HOST_BACKOFF: Lazy<Mutex<HashMap<String, Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

#[derive(Clone)]
pub(super) struct CachedItem {
    pub data: Bytes,
    pub content_type: String,
    pub etag: Option<HeaderValue>,
    pub last_modified: Option<HeaderValue>,
    pub policy: (u64, bool),
    pub created: Instant,
    pub last_access: Instant,
}

#[derive(Clone)]
enum FlightOutcome {
    Cached(CachedItem),
    RateLimited {
        status: StatusCode,
        retry_after: Option<HeaderValue>,
    },
    Fallback,
}

#[derive(Clone, Default)]
pub(super) struct PlaylistPlan {
    pub variants: Vec<usize>,
    pub first_key: Option<usize>,
    pub first_map: Option<usize>,
    pub segments: Vec<usize>,
    pub is_vod: bool,
}

struct Inflight {
    id: u64,
    rx: watch::Receiver<Option<FlightOutcome>>,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(super) struct PrefetchState {
    entries: Mutex<HashMap<usize, CachedItem>>,
    inflight: Mutex<HashMap<usize, Inflight>>,
    segment_order: Mutex<HashMap<usize, (Arc<Vec<usize>>, usize)>>,
    rendition_heads: Mutex<HashMap<usize, (Arc<Vec<usize>>, usize, Instant)>>,
    pending_lookahead: Mutex<Vec<usize>>,
    playlist_plans: Mutex<HashMap<usize, PlaylistPlan>>,
    oversized_segments: AtomicBool,
    session_bytes: AtomicUsize,
}

impl Drop for PrefetchState {
    fn drop(&mut self) {
        let bytes = self.session_bytes.swap(0, Ordering::AcqRel);
        if bytes > 0 {
            sub_global_bytes(bytes);
        }
    }
}

fn sub_global_bytes(amount: usize) {
    let _ = GLOBAL_PREFETCH_BYTES.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        Some(cur.saturating_sub(amount))
    });
}

fn try_reserve_global_bytes(amount: usize) -> bool {
    GLOBAL_PREFETCH_BYTES
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            cur.checked_add(amount)
                .filter(|&next| next <= GLOBAL_PREFETCH_BUDGET)
        })
        .is_ok()
}

fn host_of(raw_url: &str) -> Option<String> {
    url::Url::parse(raw_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

pub(super) fn record_host_backoff(raw_url: &str, headers: &HeaderMap) {
    let Some(host) = host_of(raw_url) else {
        return;
    };
    let retry_sec = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(15, 600))
        .unwrap_or(30);
    let until = Instant::now() + Duration::from_secs(retry_sec);
    let mut map = HOST_BACKOFF.lock().unwrap();
    map.retain(|_, t| *t > Instant::now());
    map.entry(host)
        .and_modify(|existing| {
            if until > *existing {
                *existing = until;
            }
        })
        .or_insert(until);
}

pub(super) fn is_host_backed_off(raw_url: &str) -> bool {
    let Some(host) = host_of(raw_url) else {
        return false;
    };
    let map = HOST_BACKOFF.lock().unwrap();
    map.get(&host).is_some_and(|until| *until > Instant::now())
}

#[cfg(test)]
pub(super) fn clear_host_backoff_for_test() {
    HOST_BACKOFF.lock().unwrap().clear();
}

fn current_policy(session: &Session, r: &Resource) -> (u64, bool) {
    (
        crate::proxy::generation(),
        session.providers[&r.provider].0.strict(),
    )
}

fn has_plugin_transform(r: &Resource) -> bool {
    r.transforms
        .get(&r.kind)
        .and_then(|v| v.get("type"))
        .and_then(|v| v.as_str())
        == Some("plugin")
}

impl PrefetchState {
    pub(super) fn record_playlist(&self, playlist_index: usize, plan: PlaylistPlan) {
        if plan.is_vod && !plan.segments.is_empty() {
            let shared = Arc::new(plan.segments.clone());
            let mut order = self.segment_order.lock().unwrap();
            for (pos, &seg_index) in shared.iter().enumerate() {
                order.insert(seg_index, (shared.clone(), pos));
            }
        }
        self.playlist_plans
            .lock()
            .unwrap()
            .insert(playlist_index, plan);
    }

    pub(super) fn playlist_plan(&self, playlist_index: usize) -> Option<PlaylistPlan> {
        self.playlist_plans
            .lock()
            .unwrap()
            .get(&playlist_index)
            .cloned()
    }

    pub(super) fn next_segments(&self, current_index: usize, count: usize) -> Vec<usize> {
        let order = self.segment_order.lock().unwrap();
        let Some((list, pos)) = order.get(&current_index) else {
            return vec![];
        };
        let start = pos + 1;
        let end = (start + count).min(list.len());
        if start >= list.len() {
            return vec![];
        }
        list[start..end].to_vec()
    }

    pub(super) fn is_tracked_segment(&self, index: usize) -> bool {
        self.segment_order.lock().unwrap().contains_key(&index)
    }

    /// Record the latest foreground playback position for the playlist containing
    /// `index`, allowing multi-rendition HLS streams (e.g. separate video + audio)
    /// to retain a union prefetch window without cancelling one another.
    pub(super) fn touch_rendition(&self, index: usize) {
        let entry = self.segment_order.lock().unwrap().get(&index).cloned();
        let Some((list, pos)) = entry else {
            return;
        };
        let key = Arc::as_ptr(&list) as usize;
        let now = Instant::now();
        let mut heads = self.rendition_heads.lock().unwrap();
        heads.retain(|_, (_, _, at)| at.elapsed() < RENDITION_TTL);
        heads.insert(key, (list, pos, now));
    }

    pub(super) fn active_window_indices(&self, window: usize) -> Vec<usize> {
        let mut heads = self.rendition_heads.lock().unwrap();
        heads.retain(|_, (_, _, at)| at.elapsed() < RENDITION_TTL);
        let mut keep = Vec::new();
        for (list, pos, _) in heads.values() {
            let end = (*pos + 1 + window).min(list.len());
            if *pos < list.len() {
                for &seg_idx in &list[*pos..end] {
                    if !keep.contains(&seg_idx) {
                        keep.push(seg_idx);
                    }
                }
            }
        }
        keep
    }

    pub(super) fn queue_pending_lookahead(&self, index: usize) {
        let mut pending = self.pending_lookahead.lock().unwrap();
        if !pending.contains(&index) {
            pending.push(index);
        }
    }

    pub(super) fn take_pending_lookahead(&self) -> Vec<usize> {
        std::mem::take(&mut *self.pending_lookahead.lock().unwrap())
    }

    pub(super) fn cancel_all(&self) {
        let mut inflight = self.inflight.lock().unwrap();
        for (_, item) in inflight.drain() {
            item.cancel.cancel();
        }
    }

    pub(super) fn cancel_outside_window(&self, keep: &[usize]) {
        let mut inflight = self.inflight.lock().unwrap();
        inflight.retain(|idx, item| {
            if keep.contains(idx) {
                true
            } else {
                item.cancel.cancel();
                false
            }
        });
    }

    pub(super) fn clear_entries(&self) -> usize {
        let mut entries = self.entries.lock().unwrap();
        let mut freed = 0usize;
        for (_, item) in entries.drain() {
            freed += item.data.len();
        }
        if freed > 0 {
            self.session_bytes.fetch_sub(
                freed.min(self.session_bytes.load(Ordering::Acquire)),
                Ordering::AcqRel,
            );
            sub_global_bytes(freed);
        }
        freed
    }

    fn sweep_expired_locked(&self, entries: &mut HashMap<usize, CachedItem>) {
        let mut freed = 0usize;
        entries.retain(|_, e| {
            if e.created.elapsed() >= PREFETCH_TTL {
                freed += e.data.len();
                false
            } else {
                true
            }
        });
        if freed > 0 {
            self.session_bytes.fetch_sub(
                freed.min(self.session_bytes.load(Ordering::Acquire)),
                Ordering::AcqRel,
            );
            sub_global_bytes(freed);
        }
    }

    pub(super) fn get_cached(&self, index: usize, policy: (u64, bool)) -> Option<CachedItem> {
        let mut entries = self.entries.lock().unwrap();
        let expired = entries
            .get(&index)
            .is_some_and(|e| e.created.elapsed() >= PREFETCH_TTL || e.policy != policy);
        if expired {
            if let Some(old) = entries.remove(&index) {
                let len = old.data.len();
                self.session_bytes.fetch_sub(
                    len.min(self.session_bytes.load(Ordering::Acquire)),
                    Ordering::AcqRel,
                );
                sub_global_bytes(len);
            }
            return None;
        }
        if let Some(entry) = entries.get_mut(&index) {
            entry.last_access = Instant::now();
            return Some(entry.clone());
        }
        None
    }

    fn get_inflight(&self, index: usize) -> Option<watch::Receiver<Option<FlightOutcome>>> {
        let inflight = self.inflight.lock().unwrap();
        inflight.get(&index).map(|i| i.rx.clone())
    }

    pub(super) fn insert_cached(
        &self,
        manager: &PluginManager,
        current_session_id: &str,
        index: usize,
        item: CachedItem,
    ) {
        let new_len = item.data.len();
        if new_len == 0 || new_len > MAX_PREFETCH_SEGMENT || new_len > SESSION_PREFETCH_BUDGET {
            return;
        }
        {
            let mut entries = self.entries.lock().unwrap();
            self.sweep_expired_locked(&mut entries);
        }
        let mut reserved = try_reserve_global_bytes(new_len);
        // Evict from other sessions first if atomic global reservation failed.
        if !reserved {
            let others: Vec<Arc<Session>> = manager
                .sessions
                .sessions
                .lock()
                .unwrap()
                .iter()
                .filter(|(sid, _)| sid.as_str() != current_session_id)
                .map(|(_, s)| s.clone())
                .collect();
            for other in others {
                other.prefetch.clear_entries();
                if try_reserve_global_bytes(new_len) {
                    reserved = true;
                    break;
                }
            }
        }
        let mut entries = self.entries.lock().unwrap();
        if let Some(old) = entries.remove(&index) {
            let len = old.data.len();
            self.session_bytes.fetch_sub(
                len.min(self.session_bytes.load(Ordering::Acquire)),
                Ordering::AcqRel,
            );
            sub_global_bytes(len);
        }
        if !reserved {
            reserved = try_reserve_global_bytes(new_len);
        }
        // Evict oldest LRU entries in this session until both session and atomic global budgets fit.
        while !entries.is_empty()
            && (self.session_bytes.load(Ordering::Acquire) + new_len > SESSION_PREFETCH_BUDGET
                || !reserved)
        {
            let oldest = entries
                .iter()
                .min_by_key(|(_, e)| e.last_access)
                .map(|(&k, _)| k);
            let Some(oldest) = oldest else { break };
            if let Some(evicted) = entries.remove(&oldest) {
                let len = evicted.data.len();
                self.session_bytes.fetch_sub(
                    len.min(self.session_bytes.load(Ordering::Acquire)),
                    Ordering::AcqRel,
                );
                sub_global_bytes(len);
                if !reserved {
                    reserved = try_reserve_global_bytes(new_len);
                }
            }
        }
        if !reserved || self.session_bytes.load(Ordering::Acquire) + new_len > SESSION_PREFETCH_BUDGET
        {
            if reserved {
                sub_global_bytes(new_len);
            }
            return;
        }
        entries.insert(index, item);
        self.session_bytes.fetch_add(new_len, Ordering::AcqRel);
    }
}

fn if_range_matches(item: &CachedItem, if_range: &HeaderValue) -> bool {
    let Ok(raw) = if_range.to_str() else {
        return false;
    };
    let val = raw.trim();
    if val.starts_with('"') || val.starts_with("W/") {
        if val.starts_with("W/") {
            return false;
        }
        item.etag
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|etag| !etag.starts_with("W/") && etag == val)
    } else {
        item.last_modified
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|lm| lm == val)
    }
}

pub(super) fn build_cached_response(
    item: &CachedItem,
    method: &Method,
    incoming: &HeaderMap,
) -> Result<Response<Body>> {
    // Honor RFC 9110 If-Range: mismatched validator ignores Range and serves full 200 OK.
    let effective_headers = if let Some(if_range) = incoming.get("if-range") {
        if !if_range_matches(item, if_range) {
            let mut stripped = incoming.clone();
            stripped.remove("range");
            std::borrow::Cow::Owned(stripped)
        } else {
            std::borrow::Cow::Borrowed(incoming)
        }
    } else {
        std::borrow::Cow::Borrowed(incoming)
    };
    let mut resp = bounded_response(
        item.data.to_vec(),
        &item.content_type,
        method.clone(),
        effective_headers.as_ref(),
    )?;
    if let Some(etag) = &item.etag {
        resp.headers_mut().insert("etag", etag.clone());
    }
    if let Some(lm) = &item.last_modified {
        resp.headers_mut().insert("last-modified", lm.clone());
    }
    Ok(resp)
}

/// Try to serve a resource from the in-session prefetch cache or join an in-flight
/// single-flight fetch. Advances lookahead only on cache/inflight hits when no cold
/// foreground segment is actively downloading; on a cold segment miss, cancels stale
/// background prefetches so the foreground seek/load gets dedicated bandwidth.
pub(super) async fn try_serve_prefetched(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    index: usize,
    r: &Resource,
    method: &Method,
    incoming: &HeaderMap,
) -> Result<Option<Response<Body>>> {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return Ok(None);
    }
    if !matches!(r.kind.as_str(), "segment" | "playlist" | "key") {
        return Ok(None);
    }
    let tracked_segment = r.kind == "segment" && session.prefetch.is_tracked_segment(index);
    if tracked_segment {
        session.prefetch.touch_rendition(index);
    }
    let policy = current_policy(session, r);
    if let Some(item) = session.prefetch.get_cached(index, policy) {
        if tracked_segment {
            spawn_lookahead(manager, session, id, index);
        }
        return Ok(Some(build_cached_response(&item, method, incoming)?));
    }
    if let Some(mut rx) = session.prefetch.get_inflight(index) {
        if tracked_segment {
            let mut keep = session.prefetch.active_window_indices(LOOKAHEAD_WINDOW);
            if !keep.contains(&index) {
                keep.push(index);
            }
            session.prefetch.cancel_outside_window(&keep);
        }
        let deadline = tokio::time::Instant::now() + INFLIGHT_JOIN_TIMEOUT;
        loop {
            if let Some(outcome) = rx.borrow().clone() {
                match outcome {
                    FlightOutcome::Cached(item) if item.policy == policy => {
                        if tracked_segment {
                            spawn_lookahead(manager, session, id, index);
                        }
                        return Ok(Some(build_cached_response(&item, method, incoming)?));
                    }
                    FlightOutcome::RateLimited {
                        status,
                        retry_after,
                    } => {
                        let mut resp = Response::builder().status(status);
                        if let Some(v) = retry_after {
                            resp = resp.header("retry-after", v);
                        }
                        return Ok(Some(resp.body(Body::empty()).unwrap()));
                    }
                    _ => break,
                }
            }
            tokio::select! {
                _ = session.cancel.cancelled() => return Err(PluginError::cancelled()),
                _ = tokio::time::sleep_until(deadline) => break,
                changed = rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
    }
    // Cold segment miss (e.g. initial seek): cancel stale background lookahead outside
    // all active rendition windows so foreground seeks cancel stale traffic immediately
    // while separate video + audio HLS renditions do not abort one another.
    if r.kind == "segment" && *method == Method::GET {
        if tracked_segment {
            let keep = session.prefetch.active_window_indices(LOOKAHEAD_WINDOW);
            session.prefetch.cancel_outside_window(&keep);
        } else {
            session.prefetch.cancel_all();
        }
    }
    Ok(None)
}

/// Schedule lookahead prefetch for the next `LOOKAHEAD_WINDOW` segments after
/// `current_index`, cancelling any stale out-of-window tasks (Seek protection).
/// Skips spawning new background downloads while a cold foreground segment is active
/// or the host is currently under 429/503 backoff.
pub(super) fn spawn_lookahead(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    current_index: usize,
) {
    if session.prefetch.oversized_segments.load(Ordering::Acquire) {
        return;
    }
    session.prefetch.touch_rendition(current_index);
    let sample_url = session
        .resources
        .lock()
        .unwrap()
        .get(current_index)
        .map(|r| r.url.clone());
    let window = if sample_url
        .as_deref()
        .is_some_and(is_host_backed_off)
    {
        0
    } else {
        LOOKAHEAD_WINDOW
    };
    let next = session.prefetch.next_segments(current_index, window);
    let mut keep = session.prefetch.active_window_indices(window);
    if !keep.contains(&current_index) {
        keep.push(current_index);
    }
    for &idx in &next {
        if !keep.contains(&idx) {
            keep.push(idx);
        }
    }
    session.prefetch.cancel_outside_window(&keep);
    if window == 0 || manager.sessions.cold_foreground.load(Ordering::Acquire) > 0 {
        return;
    }
    for target in next {
        spawn_single_flight(manager, session, id, target);
    }
}

/// Eagerly warm the root HLS playlist (and first variant + seg0) in the background
/// right when `prepare_inner` finishes for a foreground playback session.
pub(super) fn spawn_eager_warmup(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
) {
    let manager = manager.clone();
    let session = session.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        if session.cancel.is_cancelled() {
            return;
        }
        // Step 1: single-flight fetch & rewrite root playlist (index 0).
        let Some(mut rx) = spawn_single_flight(&manager, &session, &id, 0) else {
            return;
        };
        if !matches!(
            wait_single_flight(&session.cancel, &mut rx).await,
            Ok(FlightOutcome::Cached(_))
        ) {
            return;
        }
        let Some(mut plan) = session.prefetch.playlist_plan(0) else {
            return;
        };
        // Step 2: if master playlist, follow first variant playlist.
        if !plan.variants.is_empty() {
            let variant_idx = plan.variants[0];
            if let Some(mut vrx) = spawn_single_flight(&manager, &session, &id, variant_idx) {
                if !matches!(
                    wait_single_flight(&session.cancel, &mut vrx).await,
                    Ok(FlightOutcome::Cached(_))
                ) {
                    return;
                }
            }
            plan = match session.prefetch.playlist_plan(variant_idx) {
                Some(p) => p,
                None => return,
            };
        }
        // Step 3: for VOD media playlists, warm key/map + seg0 cleanly (no burst).
        if !plan.is_vod || plan.segments.is_empty() {
            return;
        }
        if manager.sessions.cold_foreground.load(Ordering::Acquire) > 0 {
            return;
        }
        for dep in [plan.first_key, plan.first_map].into_iter().flatten() {
            spawn_single_flight(&manager, &session, &id, dep);
        }
        if let Some(&seg0) = plan.segments.first() {
            if let Some(mut srx) = spawn_single_flight(&manager, &session, &id, seg0) {
                if !matches!(
                    wait_single_flight(&session.cancel, &mut srx).await,
                    Ok(FlightOutcome::Cached(_))
                ) {
                    return;
                }
            }
        }
        if manager.sessions.cold_foreground.load(Ordering::Acquire) == 0
            && !session.prefetch.oversized_segments.load(Ordering::Acquire)
        {
            if let Some(&seg1) = plan.segments.get(1) {
                spawn_single_flight(&manager, &session, &id, seg1);
            }
        }
    });
}

async fn wait_single_flight(
    cancel: &CancellationToken,
    rx: &mut watch::Receiver<Option<FlightOutcome>>,
) -> Result<FlightOutcome> {
    let deadline = tokio::time::Instant::now() + INFLIGHT_JOIN_TIMEOUT;
    loop {
        if let Some(outcome) = rx.borrow().clone() {
            return Ok(outcome);
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            _ = tokio::time::sleep_until(deadline) => return Err(PluginError::timeout()),
            changed = rx.changed() => {
                changed.map_err(|_| PluginError::cancelled())?;
            }
        }
    }
}

fn spawn_single_flight(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    index: usize,
) -> Option<watch::Receiver<Option<FlightOutcome>>> {
    if session.cancel.is_cancelled() {
        return None;
    }
    let resource = session.resources.lock().unwrap().get(index)?.clone();
    // Avoid speculative plugin worker calls on lookahead segments with JS transforms.
    if resource.kind == "segment" && has_plugin_transform(&resource) {
        return None;
    }
    let policy = current_policy(session, &resource);
    if session.prefetch.get_cached(index, policy).is_some()
        || session.cache.has_full_cached(index, policy)
    {
        return None;
    }
    let (flight_id, tx, rx, task_cancel) = {
        let mut inflight = session.prefetch.inflight.lock().unwrap();
        if let Some(existing) = inflight.get(&index) {
            return Some(existing.rx.clone());
        }
        let flight_id = NEXT_FLIGHT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = watch::channel(None);
        let cancel = session.cancel.child_token();
        inflight.insert(
            index,
            Inflight {
                id: flight_id,
                rx: rx.clone(),
                cancel: cancel.clone(),
            },
        );
        (flight_id, tx, rx, cancel)
    };
    let manager = manager.clone();
    let session = session.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        let outcome =
            fetch_buffered_for_cache(&manager, &session, &id, resource, policy, &task_cancel).await;
        if let FlightOutcome::Cached(ref item) = outcome {
            // Do not persistently cache dynamic/live playlists (no #EXT-X-ENDLIST and no #EXT-X-STREAM-INF).
            let cacheable = if let Some(r) = session.resources.lock().unwrap().get(index) {
                if r.kind == "playlist" {
                    let text = std::str::from_utf8(&item.data).unwrap_or("");
                    !text.contains("#EXTINF:") || text.contains("#EXT-X-ENDLIST")
                } else {
                    true
                }
            } else {
                false
            };
            if cacheable {
                session
                    .prefetch
                    .insert_cached(&manager, &id, index, item.clone());
            }
        }
        let _ = tx.send(Some(outcome));
        let mut inflight = session.prefetch.inflight.lock().unwrap();
        if inflight.get(&index).is_some_and(|cur| cur.id == flight_id) {
            inflight.remove(&index);
        }
    });
    Some(rx)
}

async fn fetch_buffered_for_cache(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    r: Resource,
    policy: (u64, bool),
    cancel: &CancellationToken,
) -> FlightOutcome {
    let _permit = tokio::select! {
        _ = cancel.cancelled() => return FlightOutcome::Fallback,
        p = LOOKAHEAD_TRANSFERS.clone().acquire_owned() => match p {
            Ok(p) => p,
            Err(_) => return FlightOutcome::Fallback,
        },
    };
    if cancel.is_cancelled() {
        return FlightOutcome::Fallback;
    }
    if r.kind == "segment"
        && (manager.sessions.cold_foreground.load(Ordering::Acquire) > 0
            || is_host_backed_off(&r.url))
    {
        return FlightOutcome::Fallback;
    }
    let limit = if r.kind == "segment" {
        MAX_PREFETCH_SEGMENT
    } else {
        MAX_RESOURCE
    };
    let resp = tokio::select! {
        _ = cancel.cancelled() => return FlightOutcome::Fallback,
        v = proxy_upstream(manager, session, id, r.clone(), Method::GET, HeaderMap::new(), limit) => match v {
            Ok(resp) => resp,
            Err(err) => {
                if r.kind == "segment"
                    && err.code == "INVALID_ARGUMENT"
                    && err.message.contains("超过缓冲预算")
                {
                    session.prefetch.oversized_segments.store(true, Ordering::Release);
                }
                return FlightOutcome::Fallback;
            }
        },
    };
    let status = resp.status();
    let headers = resp.headers().clone();
    if matches!(status.as_u16(), 429 | 503) {
        record_host_backoff(&r.url, &headers);
        return FlightOutcome::RateLimited {
            status,
            retry_after: headers.get("retry-after").cloned(),
        };
    }
    if !status.is_success() {
        return FlightOutcome::Fallback;
    }
    let expected_len = if headers.get("content-encoding").is_none() {
        headers
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<usize>().ok())
    } else {
        None
    };
    if expected_len.is_some_and(|n| n > limit) {
        if r.kind == "segment" {
            session.prefetch.oversized_segments.store(true, Ordering::Release);
        }
        return FlightOutcome::Fallback;
    }
    enum ReadOutcome {
        Ok(Bytes),
        TooLarge,
        IoError,
    }
    let read_body = async {
        let mut stream = resp.into_body().into_data_stream();
        let mut buf = Vec::new();
        while let Some(next) = stream.next().await {
            let chunk = match next {
                Ok(c) => c,
                Err(_) => return ReadOutcome::IoError,
            };
            if buf.len().saturating_add(chunk.len()) > limit {
                return ReadOutcome::TooLarge;
            }
            buf.extend_from_slice(&chunk);
        }
        if expected_len.is_some_and(|n| buf.len() != n) {
            return ReadOutcome::IoError;
        }
        ReadOutcome::Ok(Bytes::from(buf))
    };
    let data = tokio::select! {
        _ = cancel.cancelled() => return FlightOutcome::Fallback,
        res = tokio::time::timeout(PREFETCH_BODY_TIMEOUT, read_body) => match res {
            Ok(ReadOutcome::Ok(b)) => b,
            Ok(ReadOutcome::TooLarge) => {
                if r.kind == "segment" {
                    session.prefetch.oversized_segments.store(true, Ordering::Release);
                }
                return FlightOutcome::Fallback;
            }
            Ok(ReadOutcome::IoError) | Err(_) => return FlightOutcome::Fallback,
        },
    };
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let now = Instant::now();
    FlightOutcome::Cached(CachedItem {
        data,
        content_type,
        etag: headers.get("etag").cloned(),
        last_modified: headers.get("last-modified").cloned(),
        policy,
        created: now,
        last_access: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::Uri, routing::any};
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn single_connection_prefetch_caches_large_1080p_segment_and_respects_cold_foreground() {
        clear_host_backoff_for_test();
        let total_size: usize = 9 * 1024 * 1024; // 9 MiB (> 8 MiB MAX_RESOURCE, <= 16 MiB MAX_PREFETCH_SEGMENT)
        let payload: Arc<Vec<u8>> = Arc::new(vec![0x5a; total_size]);
        let seg_hits = Arc::new(AtomicUsize::new(0));
        let p_clone = payload.clone();
        let sh = seg_hits.clone();
        let router = Router::new().route(
            "/*path",
            any(move |uri: Uri| {
                let data = p_clone.clone();
                let sh = sh.clone();
                async move {
                    if uri.path() == "/seg-9mb.ts" {
                        sh.fetch_add(1, Ordering::AcqRel);
                        return Response::builder()
                            .status(200)
                            .header("content-type", "video/mp2t")
                            .header("content-length", data.len())
                            .body(Body::from((*data).clone()))
                            .unwrap();
                    }
                    Response::builder()
                        .status(429)
                        .header("retry-after", "20")
                        .body(Body::empty())
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
        let source = format!(
            r#"export const meta={{id:'fixture.prefetch',name:'Prefetch',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{getDetail({{id}}){{return {{id,title:'P',playlists:[{{id:'p',episodes:[{{id:'e1',index:1}}]}}]}};}},
resolvePlayback({{mediaId}}){{return {{streams:[{{url:'{base}/root.m3u8',format:'hls'}}]}};}}}}}});"#
        );
        manager.import_code(source, None, false).await.unwrap();
        let net = manager.network("fixture.prefetch").await.unwrap();
        let session = Arc::new(Session {
            version: 0,
            refresh_input: None,
            prepared: Mutex::new(None),
            playback: AtomicBool::new(true),
            providers: BTreeMap::from([("fixture.prefetch".into(), (net, "rev".into()))]),
            cancel: CancellationToken::new(),
            resources: Mutex::new(vec![
                Resource {
                    provider: "fixture.prefetch".into(),
                    url: format!("{base}/seg-9mb.ts"),
                    headers: json!({}),
                    kind: "segment".into(),
                    subtitle_format: None,
                    transforms: json!({}),
                    credential_origin: origin(&base).unwrap(),
                },
                Resource {
                    provider: "fixture.prefetch".into(),
                    url: format!("{base}/seg-429.ts"),
                    headers: json!({}),
                    kind: "segment".into(),
                    subtitle_format: None,
                    transforms: json!({}),
                    credential_origin: origin(&base).unwrap(),
                },
            ]),
            expires_at: None,
            cache: Default::default(),
            prefetch: Default::default(),
        });
        session.prefetch.record_playlist(
            0,
            PlaylistPlan {
                variants: vec![],
                first_key: None,
                first_map: None,
                segments: vec![0, 1],
                is_vod: true,
            },
        );
        // Cold foreground active -> lookahead must NOT spawn competing background traffic.
        manager.sessions.cold_foreground.store(1, Ordering::Release);
        spawn_lookahead(&manager, &session, "sid", 0);
        assert!(session.prefetch.get_inflight(1).is_none());
        manager.sessions.cold_foreground.store(0, Ordering::Release);

        // Single-flight prefetch fetches 9 MiB segment in 1 GET and caches it.
        let mut rx = spawn_single_flight(&manager, &session, "sid", 0).unwrap();
        let outcome = wait_single_flight(&session.cancel, &mut rx).await.unwrap();
        match outcome {
            FlightOutcome::Cached(item) => assert_eq!(item.data.len(), total_size),
            _ => panic!("expected Cached outcome"),
        }
        assert_eq!(seg_hits.load(Ordering::Acquire), 1);
        let r0 = session.resources.lock().unwrap()[0].clone();
        assert!(session
            .prefetch
            .get_cached(0, current_policy(&session, &r0))
            .is_some());

        // 429 triggers host backoff and forwards RateLimited to waiters without retry.
        let mut rx429 = spawn_single_flight(&manager, &session, "sid", 1).unwrap();
        let outcome429 = wait_single_flight(&session.cancel, &mut rx429).await.unwrap();
        assert!(matches!(
            outcome429,
            FlightOutcome::RateLimited {
                status: StatusCode::TOO_MANY_REQUESTS,
                ..
            }
        ));
        assert!(is_host_backed_off(&format!("{base}/seg-429.ts")));
        clear_host_backoff_for_test();
        server.abort();
    }

    #[test]
    fn seek_cancels_out_of_window_inflight_tasks() {
        let state = PrefetchState::default();
        let t1 = CancellationToken::new();
        let t2 = CancellationToken::new();
        let t9 = CancellationToken::new();
        {
            let mut map = state.inflight.lock().unwrap();
            for (id, idx, tok) in [
                (1u64, 1usize, t1.clone()),
                (2, 2, t2.clone()),
                (3, 9, t9.clone()),
            ] {
                let (_, rx) = watch::channel(None);
                map.insert(idx, Inflight { id, rx, cancel: tok });
            }
        }
        state.cancel_outside_window(&[8, 9, 10]);
        assert!(t1.is_cancelled());
        assert!(t2.is_cancelled());
        assert!(!t9.is_cancelled());
    }

    #[tokio::test]
    async fn build_cached_response_honors_if_range_mismatch_with_full_200() {
        use axum::body::to_bytes;
        let now = Instant::now();
        let item = CachedItem {
            data: Bytes::from_static(b"0123456789"),
            content_type: "video/mp2t".into(),
            etag: Some(HeaderValue::from_static("\"v2\"")),
            last_modified: Some(HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT")),
            policy: (0, false),
            created: now,
            last_access: now,
        };
        let mut mismatch = HeaderMap::new();
        mismatch.insert("range", HeaderValue::from_static("bytes=0-3"));
        mismatch.insert("if-range", HeaderValue::from_static("\"v1\""));
        let resp = build_cached_response(&item, &Method::GET, &mismatch).unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body.as_ref(), b"0123456789");

        let mut matched = HeaderMap::new();
        matched.insert("range", HeaderValue::from_static("bytes=0-3"));
        matched.insert("if-range", HeaderValue::from_static("\"v2\""));
        let resp = build_cached_response(&item, &Method::GET, &matched).unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body.as_ref(), b"0123");

        let mut date_matched = HeaderMap::new();
        date_matched.insert("range", HeaderValue::from_static("bytes=0-3"));
        date_matched.insert(
            "if-range",
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        let resp = build_cached_response(&item, &Method::GET, &date_matched).unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body.as_ref(), b"0123");

        let mut date_mismatch = HeaderMap::new();
        date_mismatch.insert("range", HeaderValue::from_static("bytes=0-3"));
        date_mismatch.insert(
            "if-range",
            HeaderValue::from_static("Thu, 22 Oct 2015 07:28:00 GMT"),
        );
        let resp = build_cached_response(&item, &Method::GET, &date_mismatch).unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn dual_rendition_video_and_audio_prefetch_without_mutual_cancellation() {
        clear_host_backoff_for_test();
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let hits_clone = hits.clone();
        let router = Router::new().route(
            "/*path",
            any(move |uri: Uri| {
                let hits = hits_clone.clone();
                async move {
                    let path = uri.path().to_string();
                    *hits.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                    // Small delay ensures in-flight overlap between video and audio renditions.
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    let body = format!("seg-payload:{path}").into_bytes();
                    Response::builder()
                        .status(200)
                        .header("content-type", "video/mp2t")
                        .header("content-length", body.len())
                        .body(Body::from(body))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
        let source = format!(
            r#"export const meta={{id:'fixture.dual',name:'Dual',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{getDetail({{id}}){{return {{id,title:'D',playlists:[{{id:'p',episodes:[{{id:'e1',index:1}}]}}]}};}},
resolvePlayback({{mediaId}}){{return {{streams:[{{url:'{base}/root.m3u8',format:'hls'}}]}};}}}}}});"#
        );
        manager.import_code(source, None, false).await.unwrap();
        let net = manager.network("fixture.dual").await.unwrap();
        let paths = [
            "/v0.ts", "/v1.ts", "/v2.ts", "/a0.ts", "/a1.ts", "/a2.ts",
        ];
        let resources: Vec<Resource> = paths
            .iter()
            .map(|p| Resource {
                provider: "fixture.dual".into(),
                url: format!("{base}{p}"),
                headers: json!({}),
                kind: "segment".into(),
                subtitle_format: None,
                transforms: json!({}),
                credential_origin: origin(&base).unwrap(),
            })
            .collect();
        let session = Arc::new(Session {
            version: 0,
            refresh_input: None,
            prepared: Mutex::new(None),
            playback: AtomicBool::new(true),
            providers: BTreeMap::from([("fixture.dual".into(), (net, "rev".into()))]),
            cancel: CancellationToken::new(),
            resources: Mutex::new(resources.clone()),
            expires_at: None,
            cache: Default::default(),
            prefetch: Default::default(),
        });
        // Two separate VOD playlists: video [0,1,2] and audio [3,4,5].
        session.prefetch.record_playlist(
            100,
            PlaylistPlan {
                variants: vec![],
                first_key: None,
                first_map: None,
                segments: vec![0, 1, 2],
                is_vod: true,
            },
        );
        session.prefetch.record_playlist(
            101,
            PlaylistPlan {
                variants: vec![],
                first_key: None,
                first_map: None,
                segments: vec![3, 4, 5],
                is_vod: true,
            },
        );

        // Concurrent cold startup of v0 (idx 0) and a0 (idx 3): both complete and both
        // renditions must schedule lookahead once cold_foreground drops to 0.
        {
            let mut g_v0 = ColdForegroundGuard::new(&manager, &session, "sid", 0);
            let mut g_a0 = ColdForegroundGuard::new(&manager, &session, "sid", 3);
            assert!(try_serve_prefetched(
                &manager,
                &session,
                "sid",
                0,
                &resources[0],
                &Method::GET,
                &HeaderMap::new()
            )
            .await
            .unwrap()
            .is_none());
            g_v0.mark_completed(true);
            drop(g_v0);
            assert!(try_serve_prefetched(
                &manager,
                &session,
                "sid",
                3,
                &resources[3],
                &Method::GET,
                &HeaderMap::new()
            )
            .await
            .unwrap()
            .is_none());
            g_a0.mark_completed(true);
            drop(g_a0);
        }

        // Alternating requests for v1, a1, v2, a2 must ALL hit prefetch/in-flight with
        // zero mutual cancellation and exactly 1 upstream GET per prefetched segment.
        for idx in [1usize, 4, 2, 5] {
            let resp = try_serve_prefetched(
                &manager,
                &session,
                "sid",
                idx,
                &resources[idx],
                &Method::GET,
                &HeaderMap::new(),
            )
            .await
            .unwrap();
            assert!(
                resp.is_some(),
                "expected prefetch/in-flight hit for rendition segment index {idx}"
            );
            assert_eq!(resp.unwrap().status(), StatusCode::OK);
        }
        let recorded = hits.lock().unwrap().clone();
        for path in ["/v1.ts", "/v2.ts", "/a1.ts", "/a2.ts"] {
            assert_eq!(
                recorded.get(path).copied().unwrap_or(0),
                1,
                "expected exactly 1 upstream GET for {path}, got {recorded:?}"
            );
        }
        server.abort();
    }
}
