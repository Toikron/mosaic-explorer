//! Aggregates one [`SearchIndex`] per volume into a single searchable catalog.
//! Each volume keeps its own MFT record numbering and path root; searches fan
//! out across volumes and merge into one globally-ranked result set.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use rayon::prelude::*;

use crate::application::index::{name_cmp, Hit, NameKey, SearchIndex, SearchResult};
use crate::application::search::{extract_count, extract_distinct, Matcher, SearchOptions, SortKey};

/// Ranked entry positions for one or multiple volumes.
/// - `One`: single volume (`u32` per entry).
/// - `Split`: two volumes kept unmerged (each already sorted with `dir_count` leading folders when
///   `folders_first` is on). Cold `p0` costs zero merge time, and paging ANY offset takes O(log N)
///   via binary-search partition — even at row 5,000,000+.
/// - `Many`: merged order for 3+ volumes or `distinct:` queries (5 bytes per entry).
#[derive(Clone)]
enum ViewOrder {
    One { vol: usize, order: Vec<u32> },
    Split {
        va: usize,
        a: Vec<u32>,
        a_dirs: usize,
        vb: usize,
        b: Vec<u32>,
        b_dirs: usize,
        opts: SearchOptions,
    },
    Many { vols: Vec<u8>, idxs: Vec<u32> },
}

/// Find `(i, j)` with `i + j == k` over two sorted slices such that paging from `(i, j)`
/// with tie-breaking `a <= b` matches a full sequential 2-way merge exactly.
fn kth_split(m: usize, n: usize, k: usize, cmp: impl Fn(usize, usize) -> std::cmp::Ordering) -> (usize, usize) {
    let mut lo = k.saturating_sub(n);
    let mut hi = k.min(m);
    while lo < hi {
        let i = lo + (hi - lo) / 2;
        let j = k - i;
        if cmp(i, j - 1) != std::cmp::Ordering::Greater {
            lo = i + 1;
        } else {
            hi = i;
        }
    }
    (lo, k - lo)
}

/// Append up to `want` merged hits starting at `offset` from two sorted sub-slices `a` and `b`.
fn slice_pair(
    ia: &SearchIndex,
    a: &[u32],
    ib: &SearchIndex,
    b: &[u32],
    opts: &SearchOptions,
    offset: usize,
    want: usize,
    out: &mut Vec<Hit>,
) {
    if want == 0 || offset >= a.len() + b.len() {
        return;
    }
    let (mut i, mut j) = kth_split(a.len(), b.len(), offset, |ii, jj| ia.cmp_col(a[ii], ib, b[jj], opts));
    let mut left = want;
    while left > 0 && i < a.len() && j < b.len() {
        if ia.cmp_col(a[i], ib, b[j], opts) != std::cmp::Ordering::Greater {
            if ia.contains(a[i]) {
                out.push(ia.hit(a[i]));
                left -= 1;
            }
            i += 1;
        } else {
            if ib.contains(b[j]) {
                out.push(ib.hit(b[j]));
                left -= 1;
            }
            j += 1;
        }
    }
    while left > 0 && i < a.len() {
        if ia.contains(a[i]) {
            out.push(ia.hit(a[i]));
            left -= 1;
        }
        i += 1;
    }
    while left > 0 && j < b.len() {
        if ib.contains(b[j]) {
            out.push(ib.hit(b[j]));
            left -= 1;
        }
        j += 1;
    }
}

impl ViewOrder {
    fn len(&self) -> usize {
        match self {
            ViewOrder::One { order, .. } => order.len(),
            ViewOrder::Split { a, b, .. } => a.len() + b.len(),
            ViewOrder::Many { idxs, .. } => idxs.len(),
        }
    }

    fn page(&self, volumes: &[SearchIndex], offset: usize, limit: usize) -> Vec<Hit> {
        match self {
            ViewOrder::One { vol, order } => {
                let Some(idx) = volumes.get(*vol) else { return Vec::new() };
                order.iter().skip(offset).take(limit).filter(|&&i| idx.contains(i)).map(|&i| idx.hit(i)).collect()
            }
            ViewOrder::Split { va, a, a_dirs, vb, b, b_dirs, opts } => {
                let (Some(ia), Some(ib)) = (volumes.get(*va), volumes.get(*vb)) else { return Vec::new() };
                let mut out = Vec::with_capacity(limit.min(a.len() + b.len()));
                if !opts.folders_first {
                    slice_pair(ia, a, ib, b, opts, offset, limit, &mut out);
                    return out;
                }
                let ad = (*a_dirs).min(a.len());
                let bd = (*b_dirs).min(b.len());
                let total_dirs = ad + bd;
                if offset < total_dirs {
                    slice_pair(ia, &a[..ad], ib, &b[..bd], opts, offset, limit, &mut out);
                }
                if out.len() < limit {
                    let f_off = offset.saturating_sub(total_dirs);
                    let f_want = limit - out.len();
                    slice_pair(ia, &a[ad..], ib, &b[bd..], opts, f_off, f_want, &mut out);
                }
                out
            }
            ViewOrder::Many { vols, idxs } => vols
                .iter()
                .zip(idxs.iter())
                .skip(offset)
                .take(limit)
                .filter_map(|(&vi, &i)| {
                    let idx = volumes.get(vi as usize)?;
                    idx.contains(i).then(|| idx.hit(i))
                })
                .collect(),
        }
    }
}

/// All indexed volumes.
#[derive(Default)]
pub struct Catalog {
    volumes: Vec<SearchIndex>,
    /// Bumped on every mutation, so a cached view never outlives the entries it points at.
    generation: u64,
    /// Recent queries' full ranked orders (LRU): paging (scrolling) slices them in O(1)
    /// across both single- and multi-volume catalogs instead of re-ranking on every page.
    views: Mutex<VecDeque<View>>,
    /// The last few folder/subtree listings' orders (each pane's, Home): a live refresh asks again
    /// while the disk is busy elsewhere, and gets these back unless something in the folder changed.
    listings: Mutex<VecDeque<Listing>>,
    /// Indexes swapped in (`upsert_volume`).
    swaps: u64,
}

struct View {
    key: String,
    generation: u64,
    /// Per-volume rebuild epochs: positions from an older epoch point at other entries.
    epochs: Vec<u64>,
    /// Per-volume change stamps this order is current with (see `SearchIndex::patch_all`).
    stamps: Vec<u64>,
    order: ViewOrder,
}

struct Listing {
    key: String,
    epochs: Vec<u64>,
    /// Per-volume folders listed, and per-volume change stamps when they were (see `SearchIndex::changed_under`).
    dirs: Vec<Vec<u32>>,
    stamps: Vec<u64>,
    order: ViewOrder,
}
/// Views kept (LRU) and combined entry budget (~125 MB worst case for 25M entries).
const MAX_VIEWS: usize = 4;
const MAX_VIEW_ENTRIES: usize = 25_000_000;
/// Listings kept, and the most entries one may hold (a drive root's `descendant`-sized listing isn't worth it).
const LISTINGS: usize = 8;
const LISTING_MAX: usize = 100_000;

impl Catalog {
    /// Insert a freshly-built volume index, replacing any prior index for the
    /// same drive.
    pub fn upsert_volume(&mut self, index: SearchIndex) {
        let drive = index.drive();
        self.generation += 1;
        self.listings.get_mut().clear(); // a new index counts its changes and epochs from zero again
        self.views.get_mut().clear();
        self.swaps += 1;
        match self.volumes.iter_mut().find(|v| v.drive() == drive) {
            Some(slot) => *slot = index,
            None => self.volumes.push(index),
        }
    }

    /// Mutable access to a volume's index (used by its USN watcher).
    pub fn volume_mut(&mut self, drive: char) -> Option<&mut SearchIndex> {
        self.generation += 1;
        self.volumes.iter_mut().find(|v| v.drive() == drive)
    }

    /// Shared access to a volume's index (used by the cache saver).
    pub fn volume(&self, drive: char) -> Option<&SearchIndex> {
        self.volumes.iter().find(|v| v.drive() == drive)
    }

    /// Where every live, non-directory file is (volume, position) and each volume's rebuild epoch. The content scan
    /// reads the files from these in chunks (`files_at`): `all_files()` holds a ~120-byte path per file all at once,
    /// hundreds of MB over millions of files, for as long as the scan runs.
    pub fn file_positions(&self) -> (Vec<(u16, u32)>, Vec<u64>) {
        let mut refs = Vec::new();
        for (n, v) in self.volumes.iter().enumerate() {
            refs.extend(v.live_name_order().into_iter().filter(|&i| !v.hit(i).is_dir).map(|i| (n as u16, i)));
        }
        (refs, self.volumes.iter().map(|v| v.epoch()).collect())
    }

    /// The (path, mtime unix-seconds, size) of `refs`; `None` once an index was rebuilt since `file_positions`
    /// (its positions then point at other entries).
    pub fn files_at(&self, refs: &[(u16, u32)], epochs: &[u64]) -> Option<Vec<(String, i64, i64)>> {
        if self.volumes.iter().map(|v| v.epoch()).ne(epochs.iter().copied()) {
            return None;
        }
        Some(refs.iter().filter(|&&(n, i)| self.volumes[n as usize].contains(i)).map(|&(n, i)| {
            let h = self.volumes[n as usize].hit(i);
            (h.path, h.modified / 1000, h.size)
        }).collect())
    }

    /// Search every volume and return one merged, ranked, truncated result set. A `count:N` in the query keeps only
    /// the first N: pages past it come back empty, and the total says N.
    pub fn search(&self, opts: &SearchOptions) -> SearchResult {
        self.search_cancellable(opts, None)
    }

    /// Like [`Self::search`], but cooperatively aborts and returns a `cancelled` result when `cancel` turns `true`.
    pub fn search_cancellable(&self, opts: &SearchOptions, cancel: Option<&AtomicBool>) -> SearchResult {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return SearchResult::cancelled(0);
        }
        if !opts.query.to_ascii_lowercase().contains("count:") {
            return self.search_ranked(opts, cancel);
        }
        let (query, count) = extract_count(&opts.query);
        let limit = count.map_or(opts.limit, |n| opts.limit.min(n.saturating_sub(opts.offset)));
        let mut result = self.search_ranked(&SearchOptions { query, limit, ..opts.clone() }, cancel);
        if let Some(n) = count {
            result.total = result.total.min(n);
        }
        result
    }

    fn cache_view(&self, view: View) {
        let mut vs = self.views.lock();
        if let Some(k) = vs.iter().position(|v| v.key == view.key) {
            vs.remove(k);
        }
        let new_len = view.order.len();
        while !vs.is_empty()
            && (vs.len() >= MAX_VIEWS
                || vs.iter().map(|v| v.order.len()).sum::<usize>().saturating_add(new_len) > MAX_VIEW_ENTRIES)
        {
            vs.pop_front();
        }
        vs.push_back(view);
    }

    fn search_ranked(&self, opts: &SearchOptions, cancel: Option<&AtomicBool>) -> SearchResult {
        let start = Instant::now();
        let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        if is_cancelled() {
            return SearchResult::cancelled(start.elapsed().as_millis());
        }
        // `distinct:`/`unique:` aggregates over the whole ranked result, not a per-entry test, so
        // it's pulled out of the query before compiling and applied after ranking below.
        let (query, distinct) = extract_distinct(&opts.query);
        let opts_owned;
        // an unknown field (`distinct:bogus`) is dropped too: searching for it as text would match nothing
        let lower = opts.query.to_ascii_lowercase();
        let opts = if lower.contains("distinct:") || lower.contains("unique:") {
            opts_owned = SearchOptions { query, ..opts.clone() };
            &opts_owned
        } else {
            opts
        };
        let matcher = match Matcher::compile(opts) {
            Ok(m) => m,
            Err(e) => return SearchResult::error(e, start.elapsed().as_millis()),
        };

        if self.volumes.is_empty() {
            return SearchResult {
                total: 0,
                took_ms: start.elapsed().as_millis(),
                hits: Vec::new(),
                error: None,
                capped: false,
                stamp: None,
                cancelled: false,
            };
        }

        let epochs: Vec<u64> = self.volumes.iter().map(|v| v.epoch()).collect();
        let stamps: Vec<u64> = self.volumes.iter().map(|v| v.stamp()).collect();
        let version_of = |st: &[u64]| -> u64 {
            let mut h = self.swaps << 48;
            for (i, &s) in st.iter().enumerate() {
                h ^= s.rotate_left((i * 13) as u32);
            }
            h
        };
        let make_page = |order: &ViewOrder, stamp: Option<u64>| SearchResult {
            total: order.len(),
            took_ms: start.elapsed().as_millis(),
            hits: order.page(&self.volumes, opts.offset, opts.limit),
            error: None,
            capped: false,
            stamp,
            cancelled: false,
        };

        // Everything but the page window identifies the ranked order; a distinct field
        // changes what that order contains, so it must be part of the cache key too.
        let mut key = serde_json::to_string(&SearchOptions { offset: 0, limit: 0, ..opts.clone() }).unwrap_or_default();
        if let Some(f) = &distinct {
            key += &format!("\0distinct={f}");
        }

        // Only a new or refreshed search (its first page) re-ranks after index changes; later pages reuse
        // the cached view (single- or multi-volume), so disk churn never stalls a scroll.
        if let Some(hit) = {
            let mut vs = self.views.lock();
            if let Some(k) = vs.iter().position(|v| v.key == key && v.epochs == epochs) {
                let mut v = vs.remove(k).unwrap();
                let res = if opts.offset > 0 || v.generation == self.generation {
                    Some(make_page(&v.order, None))
                } else if matcher.matches_all() && matches!(opts.sort, SortKey::Name) && distinct.is_none() {
                    match &mut v.order {
                        ViewOrder::One { vol, order } if *vol < self.volumes.len() => {
                            if self.volumes[*vol].patch_all(order, v.stamps[*vol], opts) {
                                v.generation = self.generation;
                                v.stamps[*vol] = stamps[*vol];
                                Some(make_page(&v.order, None))
                            } else {
                                None
                            }
                        }
                        ViewOrder::Split { va, a, a_dirs, vb, b, b_dirs, .. }
                            if *va < self.volumes.len() && *vb < self.volumes.len() =>
                        {
                            let (ia, ib) = (&self.volumes[*va], &self.volumes[*vb]);
                            let (sa, sb) = (v.stamps[*va], v.stamps[*vb]);
                            let (oa, ob) = rayon::join(
                                || ia.patch_all(a, sa, opts),
                                || ib.patch_all(b, sb, opts),
                            );
                            if oa && ob {
                                if opts.folders_first {
                                    *a_dirs = a.partition_point(|&i| ia.folder_like(i as usize));
                                    *b_dirs = b.partition_point(|&i| ib.folder_like(i as usize));
                                }
                                v.generation = self.generation;
                                v.stamps[*va] = stamps[*va];
                                v.stamps[*vb] = stamps[*vb];
                                Some(make_page(&v.order, None))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(r) = res {
                    vs.push_back(v);
                    Some(r)
                } else {
                    None
                }
            } else {
                None
            }
        } {
            return hit;
        }

        // A folder/subtree listing: reuse the same order unless something in or below the listed folder(s) changed.
        let dirs: Option<Vec<Vec<u32>>> = if distinct.is_none() {
            let per: Vec<Vec<u32>> = self
                .volumes
                .iter()
                .map(|v| v.listing_dirs(&matcher).unwrap_or_default())
                .collect();
            per.iter().any(|d| !d.is_empty()).then_some(per)
        } else {
            None
        };
        if let Some(dirs) = &dirs {
            let mut ls = self.listings.lock();
            if let Some(k) = ls.iter().position(|l| l.key == key && l.epochs == epochs && l.dirs == *dirs) {
                let unchanged = self.volumes.iter().enumerate().all(|(vi, vol)| {
                    dirs[vi].is_empty() || !vol.changed_under(&dirs[vi], ls[k].stamps[vi])
                });
                if unchanged {
                    let l = ls.remove(k).unwrap();
                    let ver = version_of(&l.stamps);
                    let res = make_page(&l.order, Some(ver));
                    ls.push_back(l); // most recently used last
                    return res;
                }
                ls.remove(k);
            }
        }

        if is_cancelled() {
            return SearchResult::cancelled(start.elapsed().as_millis());
        }

        // Compute ranked order outside locks so paging of other cached views keeps flowing.
        let order: ViewOrder = if self.volumes.len() == 1 {
            let only = &self.volumes[0];
            let Some(mut ord) = only.ranked_cancellable(opts, &matcher, cancel) else {
                return SearchResult::cancelled(start.elapsed().as_millis());
            };
            if let Some(field) = &distinct {
                ord = dedup_order(only, ord, field);
            }
            ViewOrder::One { vol: 0, order: ord }
        } else {
            let parts: Vec<Option<(Vec<u32>, usize)>> = self
                .volumes
                .par_iter()
                .map(|v| {
                    let (mut ord, mut dirs) = v.ranked_with_dirs(opts, &matcher, cancel)?;
                    if let Some(field) = &distinct {
                        ord = dedup_order(v, ord, field);
                        dirs = 0;
                    }
                    Some((ord, dirs))
                })
                .collect();
            if is_cancelled() || parts.iter().any(|p| p.is_none()) {
                return SearchResult::cancelled(start.elapsed().as_millis());
            }
            let non_empty: Vec<(usize, Vec<u32>, usize)> = parts
                .into_iter()
                .enumerate()
                .filter_map(|(vi, o)| o.filter(|(v, _)| !v.is_empty()).map(|(v, d)| (vi, v, d)))
                .collect();
            match non_empty.len() {
                0 => ViewOrder::One { vol: 0, order: Vec::new() },
                1 => {
                    let (vol, order, _) = non_empty.into_iter().next().unwrap();
                    ViewOrder::One { vol, order }
                }
                2 if distinct.is_none() => {
                    let mut it = non_empty.into_iter();
                    let (va, a, a_dirs) = it.next().unwrap();
                    let (vb, b, b_dirs) = it.next().unwrap();
                    ViewOrder::Split {
                        va,
                        a,
                        a_dirs,
                        vb,
                        b,
                        b_dirs,
                        opts: SearchOptions { offset: 0, limit: 0, ..opts.clone() },
                    }
                }
                _ => {
                    let raw: Vec<(usize, Vec<u32>)> = non_empty.into_iter().map(|(vi, v, _)| (vi, v)).collect();
                    let merged = match merge_orders(&self.volumes, raw, opts, cancel) {
                        Some(m) => m,
                        None => return SearchResult::cancelled(start.elapsed().as_millis()),
                    };
                    match &distinct {
                        Some(field) => dedup_view(&self.volumes, merged, field),
                        None => merged,
                    }
                }
            }
        };

        let ver = dirs.as_ref().map(|_| version_of(&stamps));
        let res = make_page(&order, ver);
        if let Some(dirs) = dirs.filter(|_| order.len() <= LISTING_MAX) {
            let mut ls = self.listings.lock();
            if ls.len() == LISTINGS {
                ls.pop_front();
            }
            ls.push_back(Listing {
                key: key.clone(),
                epochs: epochs.clone(),
                dirs,
                stamps: stamps.clone(),
                order: order.clone(),
            });
        }
        // Kept only when there are pages left to fetch: a single-page probe (e.g. folder icon check)
        // would otherwise churn the view cache.
        if order.len() > opts.offset + opts.limit {
            self.cache_view(View {
                key,
                generation: self.generation,
                epochs,
                stamps,
                order,
            });
        }
        res
    }
}

/// Merge multiple already-sorted per-volume entry orders into a single [`ViewOrder`],
/// comparing index fields directly with no [`Hit`] or path allocations.
fn merge_orders(
    volumes: &[SearchIndex],
    mut parts: Vec<(usize, Vec<u32>)>,
    opts: &SearchOptions,
    cancel: Option<&AtomicBool>,
) -> Option<ViewOrder> {
    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let total: usize = parts.iter().map(|(_, v)| v.len()).sum();
    let mut vols = Vec::with_capacity(total);
    let mut idxs = Vec::with_capacity(total);

    if parts.len() == 2 {
        let (vb, b) = parts.pop().unwrap();
        let (va, a) = parts.pop().unwrap();
        let (ia, ib) = (&volumes[va], &volumes[vb]);
        let (va_u8, vb_u8) = (va as u8, vb as u8);
        let (mut i, mut j) = (0usize, 0usize);
        let mut since_check = 0usize;
        while i < a.len() && j < b.len() {
            since_check += 1;
            if since_check >= 65_536 {
                since_check = 0;
                if is_cancelled() {
                    return None;
                }
            }
            if ia.cmp_entry(a[i], ib, b[j], opts) != std::cmp::Ordering::Greater {
                vols.push(va_u8);
                idxs.push(a[i]);
                i += 1;
            } else {
                vols.push(vb_u8);
                idxs.push(b[j]);
                j += 1;
            }
        }
        if i < a.len() {
            let rem = &a[i..];
            vols.resize(vols.len() + rem.len(), va_u8);
            idxs.extend_from_slice(rem);
        }
        if j < b.len() {
            let rem = &b[j..];
            vols.resize(vols.len() + rem.len(), vb_u8);
            idxs.extend_from_slice(rem);
        }
        return Some(ViewOrder::Many { vols, idxs });
    }

    let mut pos = vec![0usize; parts.len()];
    let mut since_check = 0usize;
    loop {
        since_check += 1;
        if since_check >= 65_536 {
            since_check = 0;
            if is_cancelled() {
                return None;
            }
        }
        let mut best: Option<(usize, usize, u32)> = None;
        for (p, &(vi, ref ord)) in parts.iter().enumerate() {
            let k = pos[p];
            if k >= ord.len() {
                continue;
            }
            let rec = ord[k];
            let take = match best {
                None => true,
                Some((_, bvi, brec)) => volumes[vi].cmp_entry(rec, &volumes[bvi], brec, opts) == std::cmp::Ordering::Less,
            };
            if take {
                best = Some((p, vi, rec));
            }
        }
        let Some((p, vi, rec)) = best else { break };
        pos[p] += 1;
        vols.push(vi as u8);
        idxs.push(rec);
    }
    Some(ViewOrder::Many { vols, idxs })
}

/// Re-rank merged hits from multiple volumes by the requested column.
pub fn sort_hits(hits: &mut [Hit], opts: &SearchOptions) {
    if opts.folders_first {
        let asc = opts.ascending;
        let sort = opts.sort;
        // Directories first, then ordered within each group by the column.
        hits.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| ordered(hit_col_cmp(a, b, sort), asc))
        });
        return;
    }
    match opts.sort {
        SortKey::Name => hits.sort_by_cached_key(|h| NameKey(h.name.to_lowercase())),
        SortKey::Path => hits.sort_by_key(|h| h.path.to_lowercase()),
        SortKey::Size => hits.sort_by_key(|h| h.size),
        SortKey::Modified => hits.sort_by_key(|h| h.modified),
        SortKey::Created => hits.sort_by_key(|h| h.created),
        SortKey::Accessed => hits.sort_by_key(|h| h.accessed),
        SortKey::Ext => hits.sort_by_key(hit_ext),
        SortKey::Attributes => hits.sort_by_key(|h| h.attributes),
    }
    if !opts.ascending {
        hits.reverse();
    }
}

fn ordered(ord: std::cmp::Ordering, ascending: bool) -> std::cmp::Ordering {
    if ascending {
        ord
    } else {
        ord.reverse()
    }
}

/// Lowercased extension of a hit's name (after the last dot), or `""`. A leading
/// dot is a dotfile, not an extension, and directories have no extension —
/// matching the UI's Ext column so the sort agrees with what's displayed.
fn hit_ext(h: &Hit) -> String {
    if h.is_dir {
        return String::new();
    }
    match h.name.rfind('.') {
        Some(i) if i > 0 => h.name[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// `distinct:field` key for one hit: `field` is `name` (case-insensitive), `ext`, or `size`.
fn dedup_key(h: &Hit, field: &str) -> String {
    match field {
        "ext" => hit_ext(h),
        "size" => h.size.to_string(),
        _ => h.name.to_lowercase(),
    }
}

/// Drop every hit after the first with a given `distinct:field` value, keeping ranked order.
fn dedup_hits(hits: &mut Vec<Hit>, field: &str) {
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| seen.insert(dedup_key(h, field)));
}

/// Same as `dedup_hits`, but over a single volume's ranked record order directly, so the caller
/// can cache the already-deduped order (see the view cache above) without building full paths.
fn dedup_order(idx: &SearchIndex, order: Vec<u32>, field: &str) -> Vec<u32> {
    let mut seen = std::collections::HashSet::new();
    order.into_iter().filter(|&i| seen.insert(idx.dedup_key(i, field))).collect()
}

/// Deduplicate a merged [`ViewOrder`] across volumes without building full paths.
fn dedup_view(volumes: &[SearchIndex], order: ViewOrder, field: &str) -> ViewOrder {
    let mut seen = std::collections::HashSet::new();
    match order {
        ViewOrder::One { vol, order } => {
            let idx = &volumes[vol];
            ViewOrder::One {
                vol,
                order: order.into_iter().filter(|&i| seen.insert(idx.dedup_key(i, field))).collect(),
            }
        }
        ViewOrder::Many { vols, idxs } => {
            let mut out_v = Vec::new();
            let mut out_i = Vec::new();
            for (v, i) in vols.into_iter().zip(idxs) {
                if seen.insert(volumes[v as usize].dedup_key(i, field)) {
                    out_v.push(v);
                    out_i.push(i);
                }
            }
            ViewOrder::Many { vols: out_v, idxs: out_i }
        }
        other => other,
    }
}

/// Compare two merged hits by a sort column, ascending.
fn hit_col_cmp(a: &Hit, b: &Hit, sort: SortKey) -> std::cmp::Ordering {
    match sort {
        SortKey::Name => name_cmp(&a.name.to_lowercase(), &b.name.to_lowercase()),
        SortKey::Path => a.path.to_lowercase().cmp(&b.path.to_lowercase()),
        SortKey::Size => a.size.cmp(&b.size),
        SortKey::Modified => a.modified.cmp(&b.modified),
        SortKey::Created => a.created.cmp(&b.created),
        SortKey::Accessed => a.accessed.cmp(&b.accessed),
        SortKey::Ext => hit_ext(a).cmp(&hit_ext(b)),
        SortKey::Attributes => a.attributes.cmp(&b.attributes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(name: &str, is_dir: bool) -> Hit {
        Hit {
            name: name.into(),
            path: format!("C:\\{name}"),
            size: if is_dir { -1 } else { 1 },
            modified: 0,
            created: 0,
            accessed: 0,
            attributes: 0,
            is_dir,
        }
    }

    fn opts(sort: SortKey, ascending: bool, folders_first: bool) -> SearchOptions {
        SearchOptions {
            sort,
            ascending,
            folders_first,
            ..SearchOptions::default()
        }
    }

    fn names(hits: &[Hit]) -> Vec<&str> {
        hits.iter().map(|h| h.name.as_str()).collect()
    }

    #[test]
    fn folders_first_groups_dirs_then_sorts_within() {
        let mut hits = vec![
            hit("b.txt", false),
            hit("zdir", true),
            hit("a.txt", false),
            hit("adir", true),
        ];
        sort_hits(&mut hits, &opts(SortKey::Name, true, true));
        assert_eq!(names(&hits), ["adir", "zdir", "a.txt", "b.txt"]);
    }

    #[test]
    fn folders_first_keeps_dirs_on_top_when_descending() {
        let mut hits = vec![hit("b.txt", false), hit("adir", true), hit("a.txt", false)];
        sort_hits(&mut hits, &opts(SortKey::Name, false, true));
        // Dirs stay grouped on top; files within the group reverse.
        assert_eq!(names(&hits), ["adir", "b.txt", "a.txt"]);
    }

    #[test]
    fn ext_sort_orders_by_extension() {
        let mut hits = vec![
            hit("a.zip", false),
            hit("b.doc", false),
            hit("c.png", false),
        ];
        sort_hits(&mut hits, &opts(SortKey::Ext, true, false));
        assert_eq!(names(&hits), ["b.doc", "c.png", "a.zip"]);
    }

    #[test]
    fn extract_distinct_pulls_the_field_and_cleans_the_query() {
        let (rest, field) = extract_distinct("report distinct:ext memo");
        assert_eq!(rest, "report memo");
        assert_eq!(field.as_deref(), Some("ext"));

        let (rest, field) = extract_distinct("just a name search");
        assert_eq!(rest, "just a name search");
        assert!(field.is_none());

        // An unrecognised field drops the operator without touching the query's `name` field kind.
        let (rest, field) = extract_distinct("report distinct:bogus");
        assert_eq!(rest, "report");
        assert!(field.is_none());
    }

    #[test]
    fn extract_count_pulls_the_number_and_drops_a_bad_one() {
        assert_eq!(extract_count("ext:pdf count:10 report"), ("ext:pdf report".into(), Some(10)));
        assert_eq!(extract_count("COUNT:5 x count:7"), ("x".into(), Some(7)));
        assert_eq!(extract_count("x count:lots"), ("x".into(), None));
        assert_eq!(extract_count("discount:x"), ("discount:x".into(), None));
    }

    #[test]
    fn dedup_hits_keeps_first_occurrence_by_field() {
        let mut hits = vec![hit("a.zip", false), hit("b.zip", false), hit("c.doc", false)];
        dedup_hits(&mut hits, "ext");
        assert_eq!(names(&hits), ["a.zip", "c.doc"]);

        let mut same_size = vec![
            Hit { size: 100, ..hit("a.txt", false) },
            Hit { size: 200, ..hit("b.txt", false) },
            Hit { size: 100, ..hit("c.txt", false) },
        ];
        dedup_hits(&mut same_size, "size");
        assert_eq!(names(&same_size), ["a.txt", "b.txt"]);
    }

    fn make_vol(drive: char, files: &[(&str, bool, u64, u64)]) -> SearchIndex {
        use crate::application::indexer::RawRecord;
        let mut idx = SearchIndex::from_parts(drive, Vec::new(), Vec::new());
        for (k, &(name, is_dir, size, mtime_ft)) in files.iter().enumerate() {
            idx.apply_upsert(RawRecord {
                record_no: 10 + k as u64,
                parent_no: 5,
                seq: 0,
                parent_seq: 0,
                name: name.into(),
                is_dir,
                size: (!is_dir).then_some(size),
                modified_ft: mtime_ft,
                created_ft: 0,
                accessed_ft: 0,
                attributes: if is_dir { 0x10 } else { 0 },
            });
        }
        idx
    }

    #[test]
    fn multi_volume_view_cache_pages_and_matches_sort() {
        let mut cat = Catalog::default();
        cat.upsert_volume(make_vol('C', &[("zebra.txt", false, 500, 0), ("dir_c", true, 0, 0), ("alpha.txt", false, 100, 0), ("mid.png", false, 300, 0)]));
        cat.upsert_volume(make_vol('D', &[("beta.txt", false, 400, 0), ("dir_a", true, 0, 0), ("omega.png", false, 200, 0)]));

        for (sort, asc, ff, want) in [
            (SortKey::Name, true, true, vec!["dir_a", "dir_c", "alpha.txt", "beta.txt", "mid.png", "omega.png", "zebra.txt"]),
            (SortKey::Name, false, true, vec!["dir_c", "dir_a", "zebra.txt", "omega.png", "mid.png", "beta.txt", "alpha.txt"]),
            (SortKey::Size, false, true, vec!["dir_c", "dir_a", "zebra.txt", "beta.txt", "mid.png", "omega.png", "alpha.txt"]),
            (SortKey::Size, true, false, vec!["dir_c", "dir_a", "alpha.txt", "omega.png", "mid.png", "beta.txt", "zebra.txt"]),
            (SortKey::Path, true, true, vec!["dir_c", "dir_a", "alpha.txt", "mid.png", "zebra.txt", "beta.txt", "omega.png"]),
        ] {
            let base = SearchOptions { sort, ascending: asc, folders_first: ff, limit: 2, offset: 0, ..SearchOptions::default() };
            let r0 = cat.search(&base);
            assert_eq!(r0.total, 7);
            let mut got: Vec<String> = r0.hits.into_iter().map(|h| h.name).collect();
            for off in (2..7).step_by(2) {
                let page = cat.search(&SearchOptions { offset: off, ..base.clone() });
                assert_eq!(page.total, 7);
                got.extend(page.hits.into_iter().map(|h| h.name));
            }
            if matches!(sort, SortKey::Size) {
                // Folders share total size 0, so compare their group position and the relative file order.
                assert_eq!(got.len(), want.len());
                assert!(got[..2].iter().all(|n| n.starts_with("dir_")));
                assert_eq!(&got[2..], &want[2..]);
            } else {
                assert_eq!(got, want, "sort={sort:?} asc={asc} ff={ff}");
            }
        }

        // distinct: and count: across multiple volumes
        let dist = cat.search(&SearchOptions { query: "distinct:ext".into(), sort: SortKey::Name, ascending: true, folders_first: true, limit: 10, offset: 0, ..SearchOptions::default() });
        assert_eq!(dist.total, 3); // "", "txt", "png"
        let capped = cat.search(&SearchOptions { query: "count:3".into(), sort: SortKey::Name, ascending: true, folders_first: true, limit: 10, offset: 0, ..SearchOptions::default() });
        assert_eq!(capped.total, 3);
        assert_eq!(capped.hits.len(), 3);

        // Bumping generation must not break paging on an already-cached multi-volume view.
        let opts = SearchOptions { sort: SortKey::Name, ascending: true, folders_first: true, limit: 3, offset: 0, ..SearchOptions::default() };
        assert_eq!(cat.search(&opts).total, 7);
        assert!(cat.volume_mut('C').is_some());
        let p2 = cat.search(&SearchOptions { offset: 3, ..opts });
        assert_eq!(p2.hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["beta.txt", "mid.png", "omega.png"]);
    }

    #[test]
    fn search_cancellable_aborts_immediately() {
        let mut cat = Catalog::default();
        cat.upsert_volume(make_vol('C', &[("a.txt", false, 1, 0), ("b.txt", false, 2, 0)]));
        let cancel = AtomicBool::new(true);
        let res = cat.search_cancellable(&SearchOptions::default(), Some(&cancel));
        assert!(res.cancelled);
        assert!(res.hits.is_empty());
    }
}
