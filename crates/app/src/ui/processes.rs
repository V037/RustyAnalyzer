//! Sortable, searchable, groupable process table with inline bandwidth bars and 60 s sparklines.
//!
//! Performance model: everything that can be derived from a snapshot (ordering, grouping,
//! formatted strings, sparkline points) is computed once when the cache key changes; the per-frame
//! path only paints the visible rows.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use egui::{Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Shape, Stroke, Vec2, pos2};
use egui_extras::{Column, TableBuilder, TableRow};
use model::{PmcCounts, PmcStatus, ProcKey, ProcessRow, Snapshot};

use super::theme::*;
use super::verdict;
use super::{History, SPARK_SECS, pmc_reason};

// ---------------------------------------------------------------------------
// Columns
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Name,
    Bottleneck,
    Bw,
    Spark,
    Cpu,
    Ws,
    Private,
    Exposure,
    Mpki,
    Ipc,
    Miss,
    Pid,
}

/// Which "unavailable" reason greys a column header.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    None,
    Pmc,
    Verdict,
}

struct ColMeta {
    col: Col,
    key: &'static str,
    label: &'static str,
    init: f32,
    min: f32,
    est: bool,
    sortable: bool,
    need: Need,
    tip: &'static str,
}

/// Display order; the index is the bit in the visibility mask.
const METAS: [ColMeta; 12] = [
    ColMeta { col: Col::Name, key: "name", label: "Name", init: 170.0, min: 110.0, est: false, sortable: true, need: Need::None, tip: "Process image name (exact). Processes with the same executable are grouped when \"Group\" is on." },
    ColMeta {
        col: Col::Bottleneck,
        key: "bottleneck",
        label: "Bottleneck",
        init: 140.0,
        min: 110.0,
        est: true,
        sortable: true,
        need: Need::Verdict,
        tip: "Likely limiting resource: compute, L3 latency, DRAM latency, DRAM streaming, DRAM bandwidth or Mixed.\nHeuristic from LLC misses/refs, cycles, IPC, loaded DRAM latency and system saturation. Dots = confidence.\nSorted by severity (DRAM bandwidth first). A group shows its highest-bandwidth member's verdict.",
    },
    ColMeta {
        col: Col::Bw,
        key: "bw",
        label: "DRAM MB/s",
        init: 100.0,
        min: 80.0,
        est: true,
        sortable: true,
        need: Need::Pmc,
        tip: "Estimated DRAM read traffic = LLC misses x 64 B.\nLLC fill traffic: demand reads, RFO stores, L2 prefetch.\nExcludes writebacks, non-temporal stores and DMA.",
    },
    ColMeta { col: Col::Spark, key: "spark", label: "60 s", init: 100.0, min: 60.0, est: true, sortable: false, need: Need::Pmc, tip: "Estimated DRAM bandwidth over the last 60 seconds (a group shows its top member)." },
    ColMeta { col: Col::Cpu, key: "cpu", label: "CPU %", init: 52.0, min: 44.0, est: false, sortable: true, need: Need::None, tip: "CPU time as percent of the whole machine (like Task Manager)." },
    ColMeta { col: Col::Ws, key: "ws", label: "Working set", init: 76.0, min: 64.0, est: false, sortable: true, need: Need::None, tip: "Physical memory currently resident for this process (exact)." },
    ColMeta { col: Col::Private, key: "private", label: "Private", init: 72.0, min: 60.0, est: false, sortable: true, need: Need::None, tip: "Private (committed, non-shared) bytes (exact)." },
    ColMeta {
        col: Col::Exposure,
        key: "exposure",
        label: "DRAM exp.",
        init: 58.0,
        min: 46.0,
        est: true,
        sortable: true,
        need: Need::Verdict,
        tip: "Fraction of cycles that would stall on DRAM if no misses overlapped:\nmisses/s x DRAM ns (idle baseline or curve-expected; loaded median only when congested) / (cycles/s / GHz).\nAn estimate that counts prefetches: an upper bound on traffic overlap, not on real stalls (see the verdict's IPC-bounded stall %).\n>= 1.2 with misses overlapping = streaming; >= 0.4 with IPC < 0.7 = latency-bound.",
    },
    ColMeta { col: Col::Mpki, key: "mpki", label: "MPKI", init: 52.0, min: 44.0, est: false, sortable: true, need: Need::Pmc, tip: "LLC misses per 1000 retired instructions. High = memory-bound code. Exact counters (a group is the true ratio of summed counts)." },
    ColMeta { col: Col::Ipc, key: "ipc", label: "IPC", init: 46.0, min: 40.0, est: false, sortable: true, need: Need::Pmc, tip: "Instructions retired per core cycle. Low IPC with high MPKI = stalled on DRAM. Exact counters." },
    ColMeta { col: Col::Miss, key: "miss", label: "LLC miss %", init: 66.0, min: 54.0, est: false, sortable: true, need: Need::Pmc, tip: "LLC misses / LLC references. Exact counter values, attributed at context switches and profile ticks." },
    ColMeta { col: Col::Pid, key: "pid", label: "PID", init: 56.0, min: 44.0, est: false, sortable: true, need: Need::None, tip: "Process ID (exact). A group shows its lowest PID." },
];

/// Columns hidden first (in this order) when the table is too narrow.
const HIDE_ORDER: [Col; 6] = [Col::Pid, Col::Miss, Col::Ipc, Col::Mpki, Col::Exposure, Col::Private];
const ALL_MASK: u16 = (1 << METAS.len()) - 1;
const NAME_BIT: u16 = 1;
const SPACING: f32 = 8.0;

fn meta(c: Col) -> &'static ColMeta {
    &METAS[bit_index(c)]
}

fn bit_index(c: Col) -> usize {
    METAS.iter().position(|m| m.col == c).unwrap_or(0)
}

fn bit(c: Col) -> u16 {
    1 << bit_index(c)
}

/// User mask minus the columns auto-hidden because `width` cannot fit their minimum widths.
fn effective_mask(user: u16, width: f32) -> u16 {
    let need = |m: u16| -> f32 {
        METAS.iter().enumerate().filter(|(i, _)| m & (1 << i) != 0).map(|(_, c)| c.min + SPACING).sum()
    };
    let mut m = user | NAME_BIT;
    for c in HIDE_ORDER {
        if need(m) <= width {
            break;
        }
        m &= !bit(c);
    }
    m
}

// ---------------------------------------------------------------------------
// Aggregation, ordering (pure)
// ---------------------------------------------------------------------------

/// Sort/format input for one table item: one process, or the aggregate of a group.
#[derive(Clone, Debug)]
struct Agg {
    name_lc: String,
    pid: u32,
    ws: u64,
    private: u64,
    /// Percent of one core, Idle excluded.
    cpu: f32,
    bw: Option<f64>,
    /// Summed counts: group MPKI/IPC are true ratios, not averages of ratios.
    pmc: Option<PmcCounts>,
    /// Index of the member whose verdict represents the item (highest bandwidth with a verdict).
    verdict: Option<usize>,
    /// Members whose verdict kind differs from `verdict`'s.
    differ: usize,
    /// Member whose sparkline represents the item (highest bandwidth).
    spark_src: usize,
}

const SYSTEM_KEY: &str = "<system>";

fn is_system(r: &ProcessRow) -> bool {
    let m = &r.mem;
    m.key.pid == 0
        || m.key.pid == 4
        || ["registry", "memory compression", "secure system"].iter().any(|n| m.name.eq_ignore_ascii_case(n))
}

fn aggregate(members: &[usize], procs: &[ProcessRow], name_lc: String) -> Agg {
    let mut a = Agg { name_lc, pid: u32::MAX, ws: 0, private: 0, cpu: 0.0, bw: None, pmc: None, verdict: None, differ: 0, spark_src: members.first().copied().unwrap_or(0) };
    let mut best_bw = f64::NEG_INFINITY;
    let mut best_v = f64::NEG_INFINITY;
    for &i in members {
        let r = &procs[i];
        a.pid = a.pid.min(r.mem.key.pid);
        a.ws += r.mem.working_set;
        a.private += r.mem.private_bytes;
        if r.mem.key.pid != 0 {
            a.cpu += r.mem.cpu_percent;
        }
        if let Some(b) = r.est_bytes_per_sec {
            *a.bw.get_or_insert(0.0) += b;
        }
        if let Some(p) = r.pmc {
            a.pmc.get_or_insert_with(PmcCounts::default).add(&p);
        }
        let bw = r.est_bytes_per_sec.unwrap_or(-1.0);
        if bw > best_bw {
            best_bw = bw;
            a.spark_src = i;
        }
        if r.bottleneck.is_some() && bw > best_v {
            best_v = bw;
            a.verdict = Some(i);
        }
    }
    if let Some(v) = a.verdict.and_then(|i| procs[i].bottleneck.as_ref()) {
        a.differ = members.iter().filter(|&&i| procs[i].bottleneck.as_ref().is_some_and(|b| b.kind != v.kind)).count();
    }
    a
}

fn sort_val(c: Col, a: &Agg, procs: &[ProcessRow]) -> f64 {
    let none = -1.0;
    let v = a.verdict.and_then(|i| procs[i].bottleneck.as_ref());
    match c {
        Col::Name => 0.0,
        Col::Pid => a.pid as f64,
        Col::Ws => a.ws as f64,
        Col::Private => a.private as f64,
        Col::Bw | Col::Spark => a.bw.unwrap_or(none),
        Col::Miss => a.pmc.and_then(|p| p.llc_miss_ratio()).unwrap_or(none),
        Col::Mpki => a.pmc.and_then(|p| p.mpki()).unwrap_or(none),
        Col::Ipc => a.pmc.and_then(|p| p.ipc()).unwrap_or(none),
        Col::Bottleneck => v.map_or(none, |b| verdict::kind_rank(b.kind) as f64 + 0.1 * b.confidence as u8 as f64),
        Col::Exposure => v.map_or(none, |b| b.dram_exposure),
        Col::Cpu => a.cpu as f64, // order is unaffected by the per-core -> machine scaling
    }
}

/// Total order: primary key (direction applies), then (name, pid) ascending so ties never jitter.
fn cmp_agg(sort: Col, desc: bool, a: &Agg, b: &Agg, procs: &[ProcessRow]) -> Ordering {
    let o = if sort == Col::Name { a.name_lc.cmp(&b.name_lc) } else { sort_val(sort, a, procs).total_cmp(&sort_val(sort, b, procs)) };
    let o = if desc { o.reverse() } else { o };
    o.then_with(|| a.name_lc.cmp(&b.name_lc)).then_with(|| a.pid.cmp(&b.pid))
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum ItemId {
    Group(String),
    Proc(ProcKey),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RowRef {
    /// Index into `State::groups`.
    Group(u32),
    /// Index into `Snapshot::processes`.
    Proc(usize),
}

struct Item {
    id: ItemId,
    /// Lowercase group key (expanded-set key); empty for plain rows.
    key: String,
    display: String,
    is_group: bool,
    system: bool,
    members: Vec<usize>,
    agg: Agg,
}

struct Plan<'a> {
    needle: &'a str,
    sort: Col,
    desc: bool,
    group: bool,
    /// Previous row order to keep (pointer is over the table).
    prev: Option<&'a [ItemId]>,
}

fn matches(r: &ProcessRow, needle: &str) -> bool {
    needle.is_empty() || r.mem.name.to_ascii_lowercase().contains(needle) || r.mem.key.pid.to_string().starts_with(needle)
}

/// Filter, group, aggregate and sort. Pure: tested directly.
fn plan_items(procs: &[ProcessRow], p: &Plan) -> Vec<Item> {
    let keep: Vec<usize> = (0..procs.len()).filter(|&i| matches(&procs[i], p.needle)).collect();
    let mut per: HashMap<usize, Agg> = HashMap::with_capacity(keep.len());
    for &i in &keep {
        per.insert(i, aggregate(&[i], procs, procs[i].mem.name.to_ascii_lowercase()));
    }
    let mut items: Vec<Item> = Vec::new();
    if p.group {
        let mut lookup: HashMap<String, usize> = HashMap::new();
        let mut buckets: Vec<(String, Vec<usize>)> = Vec::new();
        for &i in &keep {
            let k = if is_system(&procs[i]) { SYSTEM_KEY.to_string() } else { per[&i].name_lc.clone() };
            let slot = *lookup.entry(k.clone()).or_insert_with(|| {
                buckets.push((k, Vec::new()));
                buckets.len() - 1
            });
            buckets[slot].1.push(i);
        }
        for (k, members) in buckets {
            let system = k == SYSTEM_KEY;
            if members.len() == 1 && !system {
                let i = members[0];
                items.push(Item { id: ItemId::Proc(procs[i].mem.key), key: String::new(), display: procs[i].mem.name.clone(), is_group: false, system: false, agg: per[&i].clone(), members });
            } else {
                let display = if system { "System & kernel".to_string() } else { procs[members[0]].mem.name.clone() };
                let agg = aggregate(&members, procs, k.clone());
                items.push(Item { id: ItemId::Group(k.clone()), key: k, display, is_group: true, system, agg, members });
            }
        }
    } else {
        for &i in &keep {
            items.push(Item { id: ItemId::Proc(procs[i].mem.key), key: String::new(), display: procs[i].mem.name.clone(), is_group: false, system: is_system(&procs[i]), agg: per[&i].clone(), members: vec![i] });
        }
    }
    items.sort_by(|a, b| cmp_agg(p.sort, p.desc, &a.agg, &b.agg, procs));
    for it in items.iter_mut().filter(|it| it.members.len() > 1) {
        it.members.sort_by(|&a, &b| cmp_agg(p.sort, p.desc, &per[&a], &per[&b], procs));
    }
    if let Some(prev) = p.prev {
        let rank: HashMap<&ItemId, usize> = prev.iter().enumerate().map(|(i, id)| (id, i)).collect();
        // Stable sort: rows unknown to the previous order keep their sorted order at the end.
        items.sort_by_key(|it| rank.get(&it.id).copied().unwrap_or(usize::MAX));
        for it in items.iter_mut().filter(|it| it.members.len() > 1) {
            it.members.sort_by_key(|&m| rank.get(&ItemId::Proc(procs[m].mem.key)).copied().unwrap_or(usize::MAX));
        }
    }
    items
}

// ---------------------------------------------------------------------------
// Row cache
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct Cell {
    s: String,
    c: Color32,
}

impl Cell {
    fn new(s: String, c: Color32) -> Self {
        Cell { s, c }
    }
    fn none() -> Self {
        Cell { s: "—".into(), c: DIM }
    }
}

/// Everything painted for one visible row, formatted once per snapshot.
#[derive(Default)]
struct Line {
    is_group: bool,
    expanded: bool,
    dim: bool,
    indent: f32,
    name: String,
    name_color: Color32,
    exe_tip: Option<String>,
    pid: Cell,
    ws: Cell,
    private: Cell,
    cpu: Cell,
    miss: Cell,
    mpki: Cell,
    ipc: Cell,
    exp: Cell,
    /// (fraction of the busiest row, text)
    bw: Option<(f32, String)>,
    /// Row index of the verdict's owner.
    verdict: Option<usize>,
    differ: usize,
    /// Normalised (x, value / max) points over the last 60 s and the line colour.
    spark: Option<(Vec<[f32; 2]>, Color32)>,
}

fn fade(c: Color32, dim: bool) -> Color32 {
    if dim { with_alpha(c, 130) } else { c }
}

fn spark_points(series: &super::ProcSeries, now: f64) -> Option<(Vec<[f32; 2]>, Color32)> {
    let t0 = now - SPARK_SECS;
    let mut max = 1e6f32;
    for &(t, v) in series.samples.iter().rev() {
        if t < t0 {
            break;
        }
        max = max.max(v);
    }
    let pts: Vec<[f32; 2]> = series.samples.iter().filter(|s| s.0 >= t0).map(|&(t, v)| [((t - t0) / SPARK_SECS) as f32, v / max]).collect();
    if pts.len() < 2 {
        return None;
    }
    let last = series.samples.back().map(|s| s.1).unwrap_or(0.0);
    Some((pts, heat((last / 4.0e9).sqrt().min(1.0))))
}

struct LineCx<'a> {
    procs: &'a [ProcessRow],
    hist: &'a History,
    now: f64,
    running: bool,
    ncpu: f32,
    max_bw: f64,
    grouped: bool,
}

#[allow(clippy::too_many_arguments)]
fn make_line(cx: &LineCx, agg: &Agg, count: usize, display: &str, is_group: bool, expanded: bool, system: bool, indent: f32, single: Option<usize>) -> Line {
    let (running, dim_row) = (cx.running, system);
    let col = |c: Color32| fade(c, dim_row);
    let pm = agg.pmc.filter(|_| running);
    let verdict_row = agg.verdict.filter(|_| running);
    let exposure = verdict_row.and_then(|i| cx.procs[i].bottleneck.as_ref()).map(|b| b.dram_exposure);
    let idle = single.is_some_and(|i| cx.procs[i].mem.key.pid == 0);
    let spark = if running { cx.hist.per_proc.get(&cx.procs[agg.spark_src].mem.key).and_then(|s| spark_points(s, cx.now)) } else { None };
    let name = if is_group { format!("{display} ×{count}") } else { display.to_string() };
    Line {
        is_group,
        expanded,
        dim: dim_row,
        indent,
        name,
        name_color: col(TEXT),
        exe_tip: single.and_then(|i| cx.procs[i].mem.exe_path.clone()),
        pid: if is_group { Cell::default() } else { Cell::new(agg.pid.to_string(), col(TEXT)) },
        ws: Cell::new(fmt_bytes(agg.ws), col(TEXT)),
        private: Cell::new(fmt_bytes(agg.private), col(TEXT)),
        cpu: if idle { Cell::none() } else { Cell::new(format!("{:.1}", agg.cpu / cx.ncpu), col(TEXT)) },
        miss: pm.and_then(|p| p.llc_miss_ratio()).map_or_else(Cell::none, |v| Cell::new(format!("{:.1}", v * 100.0), col(TEXT))),
        mpki: pm.and_then(|p| p.mpki()).map_or_else(Cell::none, |v| Cell::new(format!("{v:.2}"), col(heat_text(v / 30.0)))),
        ipc: pm.and_then(|p| p.ipc()).map_or_else(Cell::none, |v| Cell::new(format!("{v:.2}"), col(TEXT))),
        exp: exposure.map_or_else(Cell::none, |v| Cell::new(format!("{v:.2}"), col(heat_text(v / 2.0)))),
        bw: match (running, agg.bw) {
            (true, Some(bw)) => Some((((bw / cx.max_bw).clamp(0.0, 1.0)) as f32, format!("{:.1}", bw / 1e6))),
            _ => None,
        },
        verdict: verdict_row,
        differ: if is_group { agg.differ } else { 0 },
        spark,
    }
}

struct Built {
    order: Vec<RowRef>,
    lines: Vec<Line>,
    groups: Vec<String>,
    ids: Vec<ItemId>,
    max_bw: f64,
}

fn build(procs: &[ProcessRow], hist: &History, now: f64, running: bool, ncpu: f32, expanded: &HashSet<String>, p: &Plan) -> Built {
    let items = plan_items(procs, p);
    let max_bw = items.iter().filter_map(|it| it.agg.bw).chain(procs.iter().filter_map(|r| r.est_bytes_per_sec)).fold(1.0f64, f64::max);
    let cx = LineCx { procs, hist, now, running, ncpu, max_bw, grouped: p.group };
    let mut b = Built { order: Vec::with_capacity(items.len()), lines: Vec::with_capacity(items.len()), groups: Vec::new(), ids: Vec::new(), max_bw };
    let plain_indent = if cx.grouped { 16.0 } else { 0.0 };
    for it in &items {
        b.ids.push(it.id.clone());
        if it.is_group {
            let open = expanded.contains(&it.key);
            let gi = b.groups.len() as u32;
            b.groups.push(it.key.clone());
            b.order.push(RowRef::Group(gi));
            b.lines.push(make_line(&cx, &it.agg, it.members.len(), &it.display, true, open, it.system, 0.0, None));
            for &m in &it.members {
                b.ids.push(ItemId::Proc(procs[m].mem.key));
                if open {
                    let a = aggregate(&[m], procs, procs[m].mem.name.to_ascii_lowercase());
                    b.order.push(RowRef::Proc(m));
                    b.lines.push(make_line(&cx, &a, 1, &procs[m].mem.name, false, false, it.system, 30.0, Some(m)));
                }
            }
        } else {
            let m = it.members[0];
            b.order.push(RowRef::Proc(m));
            b.lines.push(make_line(&cx, &it.agg, 1, &it.display, false, false, it.system, plain_indent, Some(m)));
        }
    }
    b
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct Key {
    taken_at: SystemTime,
    sort: Col,
    desc: bool,
    needle: String,
    group: bool,
    expand_gen: u32,
    hovering: bool,
}

pub struct State {
    search: String,
    sort: Col,
    desc: bool,
    group: bool,
    /// User-chosen visible columns (bit = index in `METAS`).
    mask: u16,
    expanded: HashSet<String>,
    expand_gen: u32,
    /// Selected process (mirrors the app-wide selection).
    pub selected: Option<ProcKey>,
    focus_search: bool,
    cache_key: Option<Key>,
    order: Vec<RowRef>,
    lines: Vec<Line>,
    groups: Vec<String>,
    /// Item ids of the last build, in display order (used to freeze the order under the pointer).
    prev_ids: Vec<ItemId>,
    max_bw: f64,
    /// Per-snapshot derived strings.
    derived_at: Option<SystemTime>,
    running: bool,
    ncpu: f32,
    reason: Option<String>,
    bn_reason: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            search: String::new(),
            sort: Col::Bw,
            desc: true,
            group: true,
            mask: ALL_MASK,
            expanded: HashSet::new(),
            expand_gen: 0,
            selected: None,
            focus_search: false,
            cache_key: None,
            order: Vec::new(),
            lines: Vec::new(),
            groups: Vec::new(),
            prev_ids: Vec::new(),
            max_bw: 1.0,
            derived_at: None,
            running: false,
            ncpu: 1.0,
            reason: None,
            bn_reason: None,
        }
    }
}

impl State {
    /// Focus the search box (takes effect the next time the table is shown).
    pub fn request_search_focus(&mut self) {
        self.focus_search = true;
    }

    /// Clear the search text; true if there was something to clear.
    pub fn clear_search(&mut self) -> bool {
        let had = !self.search.is_empty();
        self.search.clear();
        had
    }

    /// `key=value` lines: sort, desc, cols (hex bit mask), group.
    pub fn to_prefs(&self) -> String {
        format!("sort={}\ndesc={}\ncols={:x}\ngroup={}\n", meta(self.sort).key, self.desc as u8, self.mask, self.group as u8)
    }

    /// Tolerant parser: unknown or malformed keys are ignored, missing ones keep their default.
    pub fn from_prefs(s: &str) -> Self {
        let mut st = State::default();
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "sort" => {
                    if let Some(m) = METAS.iter().find(|m| m.key == v && m.sortable) {
                        st.sort = m.col;
                    }
                }
                "desc" => st.desc = matches!(v, "1" | "true"),
                "cols" => {
                    if let Ok(m) = u16::from_str_radix(v, 16) {
                        st.mask = (m & ALL_MASK) | NAME_BIT;
                    }
                }
                "group" => st.group = matches!(v, "1" | "true"),
                _ => {}
            }
        }
        st
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

/// Deterministic id of the search box (shared with the shell for focus / Esc handling).
pub(crate) fn search_id() -> egui::Id {
    egui::Id::unique("proc_search")
}

fn columns_menu(ui: &mut egui::Ui, mask: &mut u16) {
    for (i, m) in METAS.iter().enumerate() {
        let mut on = *mask & (1 << i) != 0;
        let resp = ui.add_enabled(m.col != Col::Name, egui::Checkbox::new(&mut on, m.label));
        if resp.changed() {
            *mask = (*mask & !(1 << i)) | ((on as u16) << i);
        }
    }
    ui.separator();
    if ui.button("Show all").clicked() {
        *mask = ALL_MASK;
    }
    ui.label(dim("Narrow windows auto-hide the right-most columns."));
}

fn heat_text(t: f64) -> Color32 {
    if t < 0.33 { TEXT } else { heat(t as f32) }
}

fn triangle(ui: &egui::Ui, rect: Rect, dir: Dir, color: Color32) {
    let (l, r, t, b, c) = (rect.left(), rect.right(), rect.top(), rect.bottom(), rect.center());
    let pts = match dir {
        Dir::Down => vec![pos2(l, t), pos2(r, t), pos2(c.x, b)],
        Dir::Up => vec![pos2(l, b), pos2(r, b), pos2(c.x, t)],
        Dir::Right => vec![pos2(l, t), pos2(r, c.y), pos2(l, b)],
    };
    ui.painter().add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

#[derive(Clone, Copy)]
enum Dir {
    Up,
    Down,
    Right,
}

fn hdr(h: &mut TableRow<'_, '_>, st: &mut State, m: &ColMeta, reason: Option<&str>, bn_reason: Option<&str>) {
    let grey = match m.need {
        Need::None => None,
        Need::Pmc => reason,
        Need::Verdict => bn_reason,
    };
    h.col(|ui| {
        let active = m.sortable && st.sort == m.col;
        let color = if grey.is_some() { DIM } else if active { CYAN } else { TEXT };
        let text = RichText::new(m.label).strong().size(12.5).color(color);
        let resp = if m.sortable { ui.add(egui::Label::new(text).sense(Sense::click())) } else { ui.label(text) };
        if active {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 6.0), Sense::hover());
            triangle(ui, rect, if st.desc { Dir::Down } else { Dir::Up }, color);
        }
        let mut tip = m.tip.to_string();
        if m.est {
            tip.push_str("\n\nEstimate (est.), not a measurement.");
        }
        if let Some(why) = grey {
            tip = format!("{tip}\n\nUnavailable: {why}");
        }
        let resp = resp.on_hover_text(tip);
        if m.sortable && resp.clicked() {
            if st.sort == m.col {
                st.desc = !st.desc;
            } else {
                st.sort = m.col;
                st.desc = m.col != Col::Name;
            }
        }
        resp.context_menu(|ui| columns_menu(ui, &mut st.mask));
    });
}

/// Per-frame constants for painting a row.
struct PaintCx<'a> {
    procs: &'a [ProcessRow],
    font: FontId,
    half_spacing: f32,
    bn_reason: Option<&'a str>,
}

/// Right-aligned monospace number painted into the cell rect (cheap: no widget, no layout pass).
fn cell_num(ui: &egui::Ui, cx: &PaintCx, c: &Cell) {
    if c.s.is_empty() {
        return;
    }
    let rect = ui.max_rect();
    ui.painter().text(rect.right_center() - Vec2::new(cx.half_spacing, 0.0), Align2::RIGHT_CENTER, &c.s, cx.font.clone(), c.c);
}

fn paint_cell(ui: &mut egui::Ui, col: Col, ln: &Line, cx: &PaintCx) {
    match col {
        Col::Name => {
            if ln.is_group {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
                triangle(ui, rect, if ln.expanded { Dir::Down } else { Dir::Right }, ln.name_color);
            } else if ln.indent > 0.0 {
                ui.add_space(ln.indent);
            }
            let r = ui.label(RichText::new(&ln.name).color(ln.name_color).strong().size(if ln.is_group { 13.0 } else { 12.5 }));
            if let Some(p) = &ln.exe_tip {
                r.on_hover_text(p);
            }
        }
        Col::Bottleneck => match ln.verdict.and_then(|i| cx.procs[i].bottleneck.as_ref()) {
            Some(b) => {
                let resp = verdict::chip_cell(ui, b);
                resp.on_hover_ui(|ui| {
                    verdict::details(ui, b);
                    if ln.differ > 0 {
                        ui.add_space(2.0);
                        ui.label(dim(format!("group verdict = highest-bandwidth member ({} differ)", ln.differ)));
                    }
                });
            }
            None => {
                ui.label(dim("—")).on_hover_text(cx.bn_reason.unwrap_or("no verdict for this process"));
            }
        },
        Col::Bw => match &ln.bw {
            Some((u, s)) => {
                let full = ui.max_rect();
                let rect = Rect::from_center_size(full.center(), Vec2::new(full.width(), 16.0));
                let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width() * u, rect.height()));
                ui.painter().rect_filled(bar, 2.0, with_alpha(heat(u.sqrt()), if ln.dim { 50 } else { 90 }));
                ui.painter().text(rect.right_center() - Vec2::new(3.0, 0.0), Align2::RIGHT_CENTER, s, FontId::monospace(12.0), fade(TEXT, ln.dim));
            }
            None => cell_num(ui, cx, &Cell::none()),
        },
        Col::Spark => {
            if let Some((pts, color)) = &ln.spark {
                let full = ui.max_rect();
                let rect = Rect::from_center_size(full.center(), Vec2::new(full.width(), 16.0));
                let pos: Vec<egui::Pos2> = pts.iter().map(|&[x, y]| pos2(rect.left() + x * rect.width(), rect.bottom() - 1.0 - y * (rect.height() - 2.0))).collect();
                ui.painter().add(Shape::line(pos, Stroke::new(1.2, fade(*color, ln.dim))));
            }
        }
        Col::Cpu => cell_num(ui, cx, &ln.cpu),
        Col::Ws => cell_num(ui, cx, &ln.ws),
        Col::Private => cell_num(ui, cx, &ln.private),
        Col::Exposure => cell_num(ui, cx, &ln.exp),
        Col::Mpki => cell_num(ui, cx, &ln.mpki),
        Col::Ipc => cell_num(ui, cx, &ln.ipc),
        Col::Miss => cell_num(ui, cx, &ln.miss),
        Col::Pid => cell_num(ui, cx, &ln.pid),
    }
}

pub fn show(ui: &mut egui::Ui, st: &mut State, snap: &Snapshot, hist: &History, now: f64, selected: &mut Option<ProcKey>) {
    st.selected = *selected;
    if st.derived_at != Some(snap.taken_at) {
        st.derived_at = Some(snap.taken_at);
        st.running = snap.pmc_status == PmcStatus::Running;
        st.ncpu = snap.logical_cpus.max(1) as f32;
        st.reason = pmc_reason(&snap.pmc_status);
        // Bottleneck verdicts need both PMC counters and the latency probe.
        st.bn_reason = st
            .reason
            .as_ref()
            .map(|r| format!("needs hardware counters: {r}"))
            .or_else(|| snap.latency.is_none().then(|| "latency probe has no data yet".to_string()));
    }

    let search_id = search_id();
    if std::mem::take(&mut st.focus_search) {
        ui.memory_mut(|m| m.request_focus(search_id));
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut st.search).id(search_id).hint_text("Search name or PID").desired_width(220.0));
        if !st.search.is_empty() && ui.small_button("x").clicked() {
            st.search.clear();
        }
        ui.checkbox(&mut st.group, "Group").on_hover_text("Group processes by executable name");
        ui.menu_button("Columns", |ui| columns_menu(ui, &mut st.mask));
        if let Some(r) = &st.reason {
            ui.label(RichText::new(format!("PMC columns greyed: {r}")).color(AMBER).size(12.0));
        }
    });
    ui.add_space(4.0);

    // Rebuild only for a new snapshot or a changed sort/search/grouping/expansion/hover state.
    let procs = &snap.processes;
    let table_rect = ui.available_rect_before_wrap();
    let hovering = ui.rect_contains_pointer(table_rect);
    let key = Key { taken_at: snap.taken_at, sort: st.sort, desc: st.desc, needle: st.search.trim().to_ascii_lowercase(), group: st.group, expand_gen: st.expand_gen, hovering };
    if st.cache_key.as_ref() != Some(&key) {
        // Under the pointer, only data changed: keep the row order so rows do not jump away.
        let freeze = hovering && st.cache_key.as_ref().is_some_and(|k| k.sort == key.sort && k.desc == key.desc && k.needle == key.needle && k.group == key.group);
        let prev = std::mem::take(&mut st.prev_ids);
        let plan = Plan { needle: &key.needle, sort: key.sort, desc: key.desc, group: key.group, prev: freeze.then_some(prev.as_slice()) };
        let b = build(procs, hist, now, st.running, st.ncpu, &st.expanded, &plan);
        st.order = b.order;
        st.lines = b.lines;
        st.groups = b.groups;
        st.prev_ids = b.ids;
        st.max_bw = b.max_bw;
        st.cache_key = Some(key);
    }

    let vis_mask = effective_mask(st.mask, ui.available_width());
    let vis: Vec<&'static ColMeta> = METAS.iter().enumerate().filter(|(i, _)| vis_mask & (1 << i) != 0).map(|(_, m)| m).collect();
    let lines = std::mem::take(&mut st.lines);
    let order = std::mem::take(&mut st.order);
    let reason = st.reason.clone();
    let bn_reason = st.bn_reason.clone();
    let cx = PaintCx { procs, font: egui::TextStyle::Monospace.resolve(ui.style()), half_spacing: ui.spacing().item_spacing.x * 0.5, bn_reason: bn_reason.as_deref() };
    let sel = st.selected;
    let mut clicked: Option<RowRef> = None;

    let avail_h = ui.available_height() - 20.0;
    let mut tb = TableBuilder::new(ui)
        .id_salt(("proc_table", vis_mask))
        .striped(true)
        .resizable(true)
        .sense(Sense::click())
        .max_scroll_height(avail_h)
        .cell_layout(Layout::left_to_right(Align::Center));
    for m in &vis {
        let c = Column::initial(m.init).at_least(m.min);
        tb = tb.column(if m.col == Col::Name { c.clip(true) } else { c });
    }
    tb.header(26.0, |mut h| {
        for m in &vis {
            hdr(&mut h, st, m, reason.as_deref(), bn_reason.as_deref());
        }
    })
    .body(|body| {
        body.rows(20.0, lines.len(), |mut row| {
            let i = row.index();
            let ln = &lines[i];
            if let RowRef::Proc(p) = order[i] {
                row.set_selected(sel == Some(procs[p].mem.key));
            }
            for m in &vis {
                row.col(|ui| paint_cell(ui, m.col, ln, &cx));
            }
            if row.response().clicked() {
                clicked = Some(order[i]);
            }
        });
    });

    match clicked {
        Some(RowRef::Group(g)) => {
            if let Some(k) = st.groups.get(g as usize).cloned() {
                if !st.expanded.remove(&k) {
                    st.expanded.insert(k);
                }
                st.expand_gen = st.expand_gen.wrapping_add(1);
            }
        }
        Some(RowRef::Proc(p)) => {
            let k = procs[p].mem.key;
            st.selected = if st.selected == Some(k) { None } else { Some(k) };
        }
        None => {}
    }
    st.lines = lines;
    st.order = order;
    *selected = st.selected;
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{BottleneckInfo, BottleneckKind, Confidence, ProcessMem};

    fn row(pid: u32, name: &str, bw: Option<f64>, pmc: Option<PmcCounts>) -> ProcessRow {
        ProcessRow { mem: ProcessMem { key: ProcKey { pid, create_time: 1 }, name: name.into(), ..Default::default() }, pmc, est_bytes_per_sec: bw, bottleneck: None }
    }

    fn info(kind: BottleneckKind) -> BottleneckInfo {
        BottleneckInfo { kind, confidence: Confidence::High, dram_exposure: 0.5, l3_exposure: 0.0, dram_stall_bound: 0.1, dram_ns_used: 80.0, reason: String::new() }
    }

    fn plan(sort: Col, desc: bool, group: bool) -> Plan<'static> {
        Plan { needle: "", sort, desc, group, prev: None }
    }

    fn pids(items: &[Item]) -> Vec<u32> {
        items.iter().map(|i| i.agg.pid).collect()
    }

    #[test]
    fn sort_ties_break_by_name_then_pid() {
        let procs = vec![row(30, "b.exe", Some(5.0), None), row(20, "a.exe", Some(5.0), None), row(10, "a.exe", Some(5.0), None), row(40, "c.exe", Some(9.0), None)];
        let it = plan_items(&procs, &plan(Col::Bw, true, false));
        assert_eq!(pids(&it), vec![40, 10, 20, 30]);
        let it = plan_items(&procs, &plan(Col::Bw, false, false));
        assert_eq!(pids(&it), vec![10, 20, 30, 40]);
        let it = plan_items(&procs, &plan(Col::Name, true, false));
        assert_eq!(pids(&it), vec![40, 30, 10, 20]);
    }

    #[test]
    fn frozen_order_keeps_rows_and_appends_new() {
        let mut procs = vec![row(1, "a.exe", Some(1.0), None), row(2, "b.exe", Some(2.0), None)];
        let first = plan_items(&procs, &plan(Col::Bw, true, false));
        let ids: Vec<ItemId> = first.iter().map(|i| i.id.clone()).collect();
        assert_eq!(pids(&first), vec![2, 1]);
        procs[0].est_bytes_per_sec = Some(10.0);
        procs.push(row(3, "c.exe", Some(99.0), None));
        let p = Plan { prev: Some(&ids), ..plan(Col::Bw, true, false) };
        assert_eq!(pids(&plan_items(&procs, &p)), vec![2, 1, 3]);
        procs.remove(1);
        assert_eq!(pids(&plan_items(&procs, &p)), vec![1, 3]);
    }

    #[test]
    fn group_aggregates_sum_counts_and_pick_top_verdict() {
        let a = PmcCounts { llc_misses: 10, llc_references: 100, instructions: 1000, cycles: 2000 };
        let b = PmcCounts { llc_misses: 30, llc_references: 100, instructions: 3000, cycles: 2000 };
        let mut procs = vec![row(1, "x.exe", Some(1e6), Some(a)), row(2, "X.exe", Some(5e6), Some(b)), row(3, "y.exe", None, None)];
        procs[0].bottleneck = Some(info(BottleneckKind::Compute));
        procs[1].bottleneck = Some(info(BottleneckKind::DramBandwidth));
        let items = plan_items(&procs, &plan(Col::Bw, true, true));
        assert_eq!(items.len(), 2);
        let g = items.iter().find(|i| i.is_group).unwrap();
        assert_eq!(g.members.len(), 2);
        assert_eq!(g.agg.bw, Some(6e6));
        let p = g.agg.pmc.unwrap();
        assert_eq!(p.llc_misses, 40);
        assert!((p.mpki().unwrap() - 10.0).abs() < 1e-9); // 40 / 4000 instr, not (10+10)/2 of ratios
        assert!((p.ipc().unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(g.agg.verdict, Some(1));
        assert_eq!(g.agg.differ, 1);
    }

    #[test]
    fn system_processes_group_even_alone_and_idle_cpu_excluded() {
        let mut procs = vec![row(0, "System Idle Process", None, None), row(4, "System", None, None), row(88, "Registry", None, None), row(7, "app.exe", None, None)];
        procs[0].mem.cpu_percent = 700.0;
        procs[1].mem.cpu_percent = 2.0;
        let items = plan_items(&procs, &plan(Col::Name, false, true));
        let sys = items.iter().find(|i| i.system).unwrap();
        assert!(sys.is_group);
        assert_eq!(sys.members.len(), 3);
        assert!((sys.agg.cpu - 2.0).abs() < 1e-6);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn prefs_roundtrip_and_tolerance() {
        let mut st = State { sort: Col::Mpki, desc: false, group: false, mask: 0x0abf, ..State::default() };
        let s = st.to_prefs();
        let back = State::from_prefs(&s);
        assert_eq!((back.sort, back.desc, back.group, back.mask), (Col::Mpki, false, false, 0x0abf));
        st = State::from_prefs("bogus\nsort=nope\ncols=zz\nfuture=1\ndesc=1");
        assert_eq!((st.sort, st.desc, st.mask), (Col::Bw, true, ALL_MASK));
    }

    #[test]
    fn narrow_width_hides_from_the_right() {
        assert_eq!(effective_mask(ALL_MASK, 5000.0), ALL_MASK);
        let m = effective_mask(ALL_MASK, 700.0);
        assert_eq!(m & bit(Col::Pid), 0);
        assert_ne!(m & bit(Col::Name), 0);
        assert_ne!(m & bit(Col::Bw), 0);
    }
}
