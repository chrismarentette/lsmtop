//! v9.15-faithful metrics shell (): banner, LANES table at the
//! top directly under the header bar (C2, id:9893f8: expand/collapse grows
//! cleanly DOWNWARD), the inference graphs (GEN leaky / PROMPT leaky /
//! KV≈ fixed 100), the 1-row sandwiched hardware strip (local targets
//! only), the GPU%/MEM% graphs, the journal pane solo at the bottom and
//! the hotkey strip. Each graph keeps an nvtop corner legend
//! (title dim + run|now / avg / max heat-tinted) AND the nvtop overlay
//! (quartile ticks on the left edge, ceiling top-right, live value cursor
//! dodging the trace), the rounded-box 8-column lane table, and the hotkey
//! strip. M6-era two-graph skeleton replaced 2026-11-04 (maintainer caught the
//! single metrics shell; shell fidelity IS the product). The
//! pty-vs-pty audit the same day caught the missing overlay/box/header —
//! parity is measured against the screen, never our own snapshot.
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, Widget},
};
use crate::engine::leaky::LeakyMax;
use crate::hist::Ring;
use crate::ui::graph_widget::{Graph, GraphOpts};
use crate::ui::theme::Theme;

/// nvtop corner legend for one graph (): dim title,
/// then name:value pairs, value colored by _heat_style(val / 100).
/// One label part on a graph's label row (maintainer 2026-11-07: no `now` —
/// the value rides the right edge; the row carries only what cannot be
/// read elsewhere).
#[derive(Clone)]
pub enum Part<'a> {
    /// heat-colored plain number
    Num(&'a str, f64),
    /// `{v:.0}%`, steady white
    Pct(&'a str, f64),
    /// pre-formatted, steady white (clk MHz etc.)
    Raw(&'a str, String),
    /// pre-formatted, painted with the four-stop thermal ramp at `frac`
    /// (C2, id:9893f8: cur/max clock ratios and DRAM load ride the ramp)
    RawHeat(&'a str, String, f64),
}

#[derive(Clone)]
pub struct Legend<'a> {
    pub title: &'a str,
    pub parts: Vec<Part<'a>>,
}

/// G1: per-pane display size. Full = weight 2, Half = weight 1, Single =
/// exactly ONE row: the nvtop legend line plus a trailing braille sparkline
/// (graphs) or a one-line ticker of the newest entry (journal).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaneSize {
    Full,
    Half,
    Single,
}

impl PaneSize {
    pub fn from_mode(s: &str) -> Self {
        match s {
            "half" => PaneSize::Half,
            "single" => PaneSize::Single,
            _ => PaneSize::Full,
        }
    }
    fn weight(self) -> u16 {
        match self {
            PaneSize::Full => 2,
            _ => 1,
        }
    }
}

/// G1: weighted panel heights over the graphs area. Full weighs 2, half
/// weighs 1 and GROWS with the leftover (the weights are floors the whole
/// area is shared by); single weighs nothing and sits at exactly one row.
/// Every non-single panel keeps >= 3 rows when the area allows (stealing
/// from the richest, B2 donor ladder), and the sum is ALWAYS exactly the
/// available height unless every visible pane is single (then the block is
/// as tall as its panes and the remainder is the table's to want).
pub fn graph_heights(
    avail: u16,
    vis: &[bool; 4],
    sizes: &[PaneSize; 4],
    gorder: &[GraphKind; 4],
) -> Vec<u16> {
    // maintainer 2026-12-16: heights come back in the CONFIGURED stack order
    // (Settings Graph-order list), not a fixed GEN→GPU walk.
    let idx: Vec<usize> = gorder.iter().map(|g| g.id()).filter(|i| vis[*i]).collect();
    if idx.is_empty() || avail == 0 {
        return Vec::new();
    }
    let n = idx.len();
    if avail < n as u16 {
        // tiny area: first come, one row each
        return (0..n).map(|i| if (i as u16) < avail { 1 } else { 0 }).collect();
    }
    let single: Vec<bool> = idx.iter().map(|i| sizes[*i] == PaneSize::Single).collect();
    let n_single = single.iter().filter(|s| **s).count() as u16;
    let rest = avail - n_single;
    let w: Vec<u16> = idx
        .iter()
        .map(|i| if sizes[*i] == PaneSize::Single { 0 } else { sizes[*i].weight() })
        .collect();
    let tw: u16 = w.iter().sum();
    let mut h: Vec<u16> = if tw == 0 {
        vec![0; n]
    } else {
        let hv: Vec<u16> = w.iter().map(|x| rest * x / tw).collect();
        let mut rem = rest - hv.iter().sum::<u16>();
        // remainder first to the heavier panels (GEN outranks on weight ties)
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|a, b| w[*b].cmp(&w[*a]).then(a.cmp(b)));
        let order: Vec<usize> = order.into_iter().filter(|i| w[*i] > 0).collect();
        let mut k = 0usize;
        let mut hv = hv;
        while rem > 0 && !order.is_empty() {
            hv[order[k % order.len()]] += 1;
            rem -= 1;
            k += 1;
        }
        hv
    };
    for i in 0..n {
        if single[i] {
            h[i] = 1;
        }
    }
    // B2 minimum-3 floor for non-single panels: donors are taken in SHRINK
    // PRIORITY over the graph ids (KV first out, then GPU, PROMPT; GEN
    // shrinks LAST); single panels are exempt and never donate.
    for i in 0..n {
        if single[i] {
            continue;
        }
        while h[i] < 3 {
            let donor = SHRINK_ORDER
                .iter()
                .find(|g| **g != idx[i] && (0..n).any(|j| idx[j] == **g && !single[j] && h[j] > 3))
                .and_then(|g| (0..n).position(|j| idx[j] == *g && !single[j]));
            match donor {
                Some(d) => {
                    h[d] -= 1;
                    h[i] += 1;
                }
                None => break,
            }
        }
    }
    h
}

/// G1: the minimum honest height of the whole graphs block — 3 rows per
/// full/half panel, 1 per single. Drives the graphs/table split AND the
/// journal pane's shrink ladder (scaling-priority law: the journal flexes
/// before graphs lose their minimum).
pub fn graphs_min(vis: &[bool; 4], sizes: &[PaneSize; 4]) -> u16 {
    (0..4)
        .filter(|i| vis[*i])
        .map(|i| if sizes[i] == PaneSize::Single { 1 } else { 3 })
        .sum()
}

/// B2: the graphs/table split. Returns (content_h, table_h, window_h).
/// `show_table = false` (lanes mode off) hands every row to the graphs.
/// Roomy regime (ideal >= min): table gets its content want, graphs own
/// the rest, pane content == window (no scroll). Squeezed regime: the
/// table drops toward a stub so graphs hold their 3-row minimum; below
/// that the graphs window is smaller than the min content and the pane
/// becomes wheel-scrollable instead of crushing panels. Invariants:
/// table_h + window_h == avail, and window_h >= min iff avail >= min.
pub fn graph_layout(avail: u16, rows: u16, min_graph: u16, show_table: bool) -> (u16, u16, u16) {
    // lanes table OFF (L cycle / chip): the pane is gone, graphs own it all
    if !show_table {
        return (avail, 0, avail);
    }
    let want_table = (rows + 3).min((avail / 5 * 3).max(3)); // R8: border+header+lanes exact — a lane that was loaded once stays as a ghost row, the bar itself never carries a spare line (maintainer 2026-11-10); never clamp(min>max)
    let ideal = avail.saturating_sub(want_table);
    if ideal >= min_graph {
        return (ideal, avail - ideal, ideal);
    }
    let table_h = avail.saturating_sub(min_graph);
    (min_graph, table_h, avail - table_h)
}

/// B2 resize scaling priority: graphs lose rows in this order and gain
/// them in reverse — GEN grows FIRST and shrinks LAST; KV shrinks FIRST
/// and grows last; GPU and PROMPT sit between, in that order.
pub const SHRINK_ORDER: [usize; 4] = [2, 3, 1, 0];

fn heat(frac: f64, theme: &Theme) -> Color {
    let f = frac.clamp(0.0, 1.0);
    if f >= 0.8 {
        theme.err
    } else if f >= 0.5 {
        theme.warn
    } else {
        theme.ok
    }
}

/// Standard xterm RGB for the ANSI palette names themes ship with, so the
/// thermal ramp can interpolate in RGB space even on the console theme
/// (whose ok/warn/err are named Green/Yellow/Red, not Rgb triples).
fn ansi_rgb(c: Color) -> Option<(u8, u8, u8)> {
    Some(match c {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::Red => (204, 0, 0),
        Color::LightRed => (255, 85, 85),
        Color::Green => (0, 204, 0),
        Color::LightGreen => (85, 255, 85),
        Color::Yellow => (204, 204, 0),
        Color::LightYellow => (255, 255, 85),
        Color::Blue => (0, 0, 238),
        Color::LightBlue => (92, 92, 255),
        Color::Magenta => (204, 0, 204),
        Color::Cyan => (0, 204, 204),
        Color::Gray | Color::DarkGray => (178, 178, 178),
        Color::White => (255, 255, 255),
        _ => return None,
    })
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> Color {
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    Color::Rgb(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// C2 (id:9893f8) thermal intensity ramp: green → yellow → orange → red.
/// Anchored on the theme's own ok/warn/err triple: the first 40 % of the
/// fraction blends ok→warn (green→yellow), the rest warn→err, which passes
/// through orange exactly when warn is a yellow. A theme whose anchors are
/// not RGB-mappable (e.g. a Color::Indexed accent) falls back to the
/// classic three-band heat(). Temp, power, clock ratio and VRAM/MEM
/// saturation all paint with this so "how hard is this silicon working"
/// reads the same color everywhere.
pub fn heat4(frac: f64, theme: &Theme) -> Color {
    let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    let (o, w, e) = match (ansi_rgb(theme.ok), ansi_rgb(theme.warn), ansi_rgb(theme.err)) {
        (Some(o), Some(w), Some(e)) => (o, w, e),
        _ => return heat(f, theme),
    };
    if f <= 0.4 {
        mix(o, w, f / 0.4)
    } else {
        mix(w, e, (f - 0.4) / 0.6)
    }
}

/// Thermal fraction for a temperature reading: 40 °C floor (idle silicon
/// is never "red"), 95 °C ceiling (the house's honest throttle neighborhood).
pub fn temp_frac(c: f64) -> f64 {
    ((c - 40.0) / (95.0 - 40.0)).clamp(0.0, 1.0)
}

fn dim(theme: &Theme) -> Style {
    Style::default().fg(theme.dim)
}

/// avg over the LAST 60 samples, max over the whole ring ().
pub fn ring_stats(ring: &Ring) -> (f64, f64) {
    let v = ring.values();
    if v.is_empty() {
        return (0.0, 0.0);
    }
    let mx = v.iter().cloned().fold(f64::MIN, f64::max);
    let start = v.len().saturating_sub(60);
    let win = &v[start..];
    let avg = win.iter().sum::<f64>() / win.len() as f64;
    (avg, mx)
}

/// : k-suffix over 999.5, integer over 99.5,
/// one decimal above 9.95, else one decimal — and a bare "0" for zero
/// (idle rails must read "0", not "0.0").
pub fn fmt_v(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v }; // IEEE -0.0 -> "0"
    let a = v.abs();
    if a >= 999.5 {
        format!("{:.1}k", v / 1000.0)
    } else if a >= 99.5 {
        format!("{v:.0}")
    } else {
        // 9.95..99.5 and everything below print one decimal; zero is bare.
        if v == 0.0 {
            "0".to_string()
        } else {
            format!("{v:.1}")
        }
    }
}

/// LANES table rate cell: the unit rides the number (maintainer 2026-11-09).
/// fmt_v tiers apply, so >=999.5 prints `1.2kt/s` (maintainer's kt/s ask).
pub fn fmt_rate(v: f64) -> String {
    if v > 0.0 {
        format!("{}t/s", fmt_v(v))
    } else {
        "\u{2014}".to_string()
    }
}

/// ONE source for the table header (maintainer 2026-11-09): PROMPT/GEN lost the
/// `t/s` (it rides the cells now), KV≈% BECAME `CACHE` (context occupancy),
/// the old CACHE became `HIT` (prompt-cache hit rate).
pub const TABLE_HEADER: [&str; 9] =
    ["LANES", "ACT", "PROMPT", "TOTAL", "GEN", "CACHE", "HIT", "CTX", "ACCEPT"];

fn put(buf: &mut Buffer, mut x: u16, y: u16, right: u16, text: &str, style: Style) {
    for ch in text.chars() {
        if x >= right {
            return;
        }
        buf[(x, y)].set_char(ch).set_style(style);
        x += 1;
    }
}
/// Erasure discipline (maintainer 2026-12-04, t_808f3cfa): `put` writes only a
/// new label's OWN characters — cells beyond its width keep whatever glyph
/// was there before. The ruler gutters are fully repainted every frame
/// (border, ticks, bottom "0", live value), so clearing the whole span
/// first kills same-row collisions AND cross-frame residue for the cost of
/// a few hundred blank cells per graph.
fn clear_gutter(buf: &mut Buffer, x0: u16, y0: u16, y1: u16, width: u16, theme: &Theme) {
    for y in y0..y1 {
        for x in x0..x0 + width {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.set_char(' ').set_style(dim(theme));
            }
        }
    }
}

/// G2: the activation letter each graph title shows for its hotkey —
/// **G**EN, **P**ROMPT, K**V**, G**U**P**U**/A**U** (GPU moved to the letter
/// 'u' because 'g' now drives GEN). None = no accent.
fn accent_index(title: &str) -> Option<usize> {
    if let Some(p) = title.find("GEN") {
        Some(p) // **G**EN
    } else if title.starts_with("PROMPT") {
        Some(0) // **P**ROMPT
    } else if title.starts_with("KV") {
        Some(1) // K**V**
    } else if let Some(p) = title.find("GPU") {
        Some(p + 2) // GP**U**
    } else if title.starts_with("APU") {
        Some(2) // AP**U** — 'u' is the GPU/APU hotkey letter
    } else {
        None
    }
}

fn draw_legend(buf: &mut Buffer, area: Rect, lg: &Legend, theme: &Theme) -> u16 {
    if area.height == 0 {
        return 0;
    }
    let mut x = area.x + 1;
    let right = area.x + area.width;
    // B5: the activation letter of each graph title rides bold+accent.
    let acc = accent_index(lg.title);
    for (j, ch) in lg.title.chars().enumerate() {
        let st = if Some(j) == acc {
            Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
        } else {
            dim(theme)
        };
        put(buf, x, area.y, right, &ch.to_string(), st);
        x += 1;
    }
    // tight spacing (maintainer): exactly one space everywhere, no padding
    x += 1;
    for part in &lg.parts {
        let (label, text, val) = match part {
            Part::Num(n, v) => (*n, format!("{v:.1}"), *v),
            Part::Pct(n, v) => (*n, format!("{v:.0}%"), *v),
            Part::Raw(n, t) => (*n, t.clone(), 0.0),
            Part::RawHeat(n, t, _) => (*n, t.clone(), 0.0),
        };
        put(buf, x, area.y, right, label, dim(theme));
        x += label.chars().count() as u16 + 1;
        let st = match part {
            Part::Num(..) => Style::default().fg(heat(val / 100.0, theme)),
            Part::RawHeat(_, _, f) => Style::default().fg(heat4(*f, theme)),
            _ => Style::default().fg(theme.fg_bright),
        };
        put(buf, x, area.y, right, &text, st);
        x += text.chars().count() as u16 + 1;
    }
    x - area.x
}

/// // port: nvtop wastes no columns: scale
/// quartiles sit into the LEFT edge, the ceiling top-RIGHT, and the live
/// value rides at the end of the line with a one-row dodge. Old-school
/// line style gets no overlay .
/// B3 (backlog): left-edge scale labels must sit on EVENLY SPACED rows —
/// the quartile set (25/50/75) rasterizes to uneven gaps whenever h-1 is
/// not divisible by 4 (h=6 -> rows 1/3/4, h=7 -> rows 2/3/5). Rule: pick
/// the interval count k whose fractions land on uniform rows — 5 bands
/// (20/40/60/80) or 3 bands (33/66) — quartiles (4) and a lone 50 (2) as
/// fallbacks; a fixed 0-100 scale (KV/GPU) prefers its meaningful 25s.
/// Returns fractions top-down; the 0-floor label is added by the caller.
fn scale_ticks(h: u16, _fixed_scale: bool) -> Vec<f64> {
    // maintainer 2026-11-07 v3: EVEN spacing above all — choose the interval
    // count whose fractions rasterize to uniform rows: quartiles first,
    // then fifths (the 0-100 graphs absorb those as clean whole percents
    // 20/40/60/80), then thirds, then the lone half. Uneven sets banned.
    let span = h.saturating_sub(1);
    if span < 2 {
        return Vec::new(); // only the floor "0" fits below two rows
    }
    for k in [4u16, 5, 3, 2] {
        let fr: Vec<f64> = (1..k).map(|i| 1.0 - f64::from(i) / f64::from(k)).collect();
        if uniform_rows(h, &fr).is_some() {
            return fr;
        }
    }
    if span >= 2 {
        vec![0.5]
    } else {
        Vec::new()
    }
}

/// do the fractions rasterize to uniformly spaced rows (floor included)?
fn uniform_rows(h: u16, fr: &[f64]) -> Option<Vec<u16>> {
    let span = f64::from(h) - 1.0;
    let mut rows: Vec<u16> = Vec::new();
    for f in fr {
        let r = ((1.0 - f) * span).round() as u16;
        if r == 0 || r >= h - 1 {
            continue; // row 0 is the legend; h-1 is the floor label
        }
        if rows.last() != Some(&r) {
            rows.push(r);
        } else {
            return None; // two labels crammed on one row
        }
    }
    if rows.len() < 2 {
        return Some(rows); // 0 or 1 label is trivially uniform
    }
    let gap = rows[1] - rows[0];
    if rows.windows(2).any(|pw| pw[1] - pw[0] != gap) || rows[rows.len() - 1] + gap != h - 1 {
        return None;
    }
    Some(rows)
}

/// left-edge label text for a fraction of the scale: k-figures for the
/// legend number, THREE chars maximum (maintainer): thousands compress to k
/// and get a tilde when rounding takes over (2500 -> ~2k); the 0-100
/// ratio graphs speak quartile glyphs or whole percents.
fn fmt3(v: f64) -> String {
    let a = v.abs();
    if a >= 999.5 {
        let ks = a / 1000.0;
        if ks >= 9.5 {
            format!("{ks:.0}k")
        } else {
            format!("~{}k", ks.floor().max(1.0))
        }
    } else if a >= 9.5 {
        format!("{a:.0}")
    } else if a == 0.0 {
        "0".to_string()
    } else {
        format!("{a:.1}")
    }
}

fn scale_label(vmax: f64, f: f64, fixed_pct: bool, log_scale: bool) -> String {
    if fixed_pct {
        if (f - 0.75).abs() < 1e-9 {
            return "¾".to_string();
        }
        if (f - 0.5).abs() < 1e-9 {
            return "½".to_string();
        }
        if (f - 0.25).abs() < 1e-9 {
            return "¼".to_string();
        }
        return format!("{:.0}", 100.0 * f);
    }
    let val = if log_scale && vmax > 0.0 {
        (1.0 + vmax).powf(f) - 1.0
    } else {
        vmax * f
    };
    fmt3(val)
}


#[cfg(test)]
mod overlay_tests {
    //! maintainer: a value near the ceiling used to paint its digits on top of
    //! the legend/ceiling row ("add a number to the number"). Row 0 is off
    //! limits for the value cursor.
    use super::*;

    /// B3 law: labels always sit on uniformly spaced rows, and the sets
    /// are exactly the spec's (20/40/60/80, 33/66, quartiles, lone 50)
    #[test]
    fn graph_heights_sum_is_exact_across_size_mixes() {
        use PaneSize::{Full, Half, Single};
        let all = [true; 4];
        let full = [Full; 4];
        for avail in 0..40u16 {
            let h = graph_heights(avail, &all, &full, &GraphKind::DEFAULT_ORDER);
            assert_eq!(h.iter().sum::<u16>(), avail, "avail={avail}");
            assert_eq!(h.len(), if avail == 0 { 0 } else { 4 });
        }
        // GEN half-sized: visibly smaller, still exact sum + min floor
        let h = graph_heights(18, &all, &[Half, Full, Full, Full], &GraphKind::DEFAULT_ORDER);
        assert!(h[0] < h[1] && h.iter().sum::<u16>() == 18 && h.iter().all(|&x| x >= 3), "{h:?}");
        // singles ride ONE row; the rest share the remainder exactly
        let h = graph_heights(18, &all, &[Single, Full, Single, Full], &GraphKind::DEFAULT_ORDER);
        assert_eq!((h[0], h[2]), (1, 1), "{h:?}");
        assert_eq!(h.iter().sum::<u16>(), 18);
        assert!(h[1] >= 3 && h[3] >= 3 && h[1] + h[3] == 16, "{h:?}");
        // all single: block collapses to one row per pane (the leftover
        // is the table's to want — documented degradation, no blank lies)
        assert_eq!(graph_heights(30, &all, &[Single; 4], &GraphKind::DEFAULT_ORDER), vec![1; 4]);
        // exact-sum law holds for every single/non-single mix too
        let sizes = [Single, Half, Single, Full];
        for avail in 4..40u16 {
            let h = graph_heights(avail, &all, &sizes, &GraphKind::DEFAULT_ORDER);
            assert_eq!(h.iter().sum::<u16>(), avail, "avail={avail}: {h:?}");
            assert_eq!((h[0], h[2]), (1, 1), "avail={avail}: {h:?}");
        }
        // hidden graphs vanish; weights renormalize
        let h2 = graph_heights(12, &[true, true, true, false], &full, &GraphKind::DEFAULT_ORDER);
        assert_eq!(h2.len(), 3);
        assert_eq!(h2.iter().sum::<u16>(), 12);
        // no visible graphs -> no rows at all
        assert!(graph_heights(20, &[false; 4], &full, &GraphKind::DEFAULT_ORDER).is_empty());
        // graphs_min drives the honest block floor: 3 per full/half, 1 per single
        assert_eq!(graphs_min(&all, &full), 12);
        assert_eq!(graphs_min(&[true, true, false, false], &[Single, Half, Full, Full]), 4);
    }

    #[test]
    fn b2_graph_layout_regimes() {
        // roomy: table gets its content want; content == window, no scroll
        // R8 (maintainer 2026-11-10) RETIRES R7's reserved status line: the box
        // never carries a spare line — a lane loaded once stays as a ghost
        // row instead, so the bar itself keeps its size. Exact fit is law.
        assert_eq!(graph_layout(30, 8, 12, true), (19, 11, 19));
        // squeezed: table falls toward a stub, graphs hold the minimum
        assert_eq!(graph_layout(14, 8, 12, true), (12, 2, 12));
        // tiny: window < content -> the pane is wheel-scrollable by 2
        assert_eq!(graph_layout(10, 8, 12, true), (12, 0, 10));
        assert_eq!(graph_layout(30, 8, 12, false), (30, 0, 30)); // lanes off
        // invariants across the range: exact split, window >= min when avail >= min
        for avail in 0..40u16 {
            let (c, t, g) = graph_layout(avail, 8, 12, true);
            assert_eq!(t + g, avail, "avail {avail}");
            assert!(c >= g, "avail {avail}");
            if avail >= 12 {
                assert!(g >= 12, "avail {avail}: window lost the minimum");
            }
            if avail >= 20 {
                assert_eq!(c, g, "avail {avail}: roomy must not scroll");
            }
        }
    }

    #[test]
    fn b2_donor_order_shrinks_kv_first_and_gen_last() {
        // size mix [GEN,PROMPT,KV,GPU] = [half,full,full,half]: floor
        // repair must steal from KV (shrink order KV,GPU,PROMPT,GEN),
        // never from GEN while anyone else can pay; singles never donate.
        use PaneSize::{Full, Half, Single};
        let h = graph_heights(13, &[true; 4], &[Half, Full, Full, Half], &GraphKind::DEFAULT_ORDER);
        assert_eq!(h.iter().sum::<u16>(), 13);
        assert!(h.iter().all(|&x| x >= 3), "{h:?}");
        for avail in 12..=24 {
            let hh = graph_heights(avail, &[true; 4], &[Half, Full, Full, Half], &GraphKind::DEFAULT_ORDER);
            assert_eq!(hh.iter().sum::<u16>(), avail, "avail {avail}");
            assert!(hh.iter().all(|&x| x >= 3), "avail {avail}: {hh:?}");
        }
        // a single pane is exempt from the floor and never donates
        let hs = graph_heights(11, &[true; 4], &[Single, Full, Full, Full], &GraphKind::DEFAULT_ORDER);
        assert_eq!(hs[0], 1);
        assert_eq!(hs.iter().sum::<u16>(), 11);
        // GEN grows FIRST: with equal weights every leftover row lands on
        // GEN, so GEN >= every other panel at all heights.
        for avail in 12..=24 {
            let hh = graph_heights(avail, &[true; 4], &[Full; 4], &GraphKind::DEFAULT_ORDER);
            assert!(hh.iter().all(|&x| hh[0] >= x), "avail {avail}: {hh:?}");
        }
        // The documented shrink ladder itself: KV, GPU, PROMPT, GEN last.
        assert_eq!(SHRINK_ORDER, [2, 3, 1, 0]);
    }

    #[test]
    fn accent_letters_mark_the_hotkey_in_every_title() {
        // G2: GEN->g, PROMPT->p, KV->v, GPU/APU->u (u freed when 'g' moved)
        let t = |s: &'static str| accent_index(s);
        assert_eq!(t("GEN t/s").map(|i| &"GEN t/s"[i..i + 1]), Some("G"));
        assert_eq!(t("PROMPT t/s").map(|i| &"PROMPT t/s"[i..i + 1]), Some("P"));
        assert_eq!(t("GPU %").map(|i| &"GPU %"[i..i + 1]), Some("U"));
        assert_eq!(t("KV≈ %").map(|i| &"KV≈ %"[i..i + 1]), Some("V"));
        assert_eq!(t("APU %").map(|i| &"APU %"[i..i + 1]), Some("U"));
        assert_eq!(accent_index("other"), None);
    }

    #[test]
    fn strip_layout_columns_match_the_painted_letters() {
        // G2 drift trap: the widget paints each WORD with the hotkey
        // letter at token.hot; the hit map uses strip_layout columns.
        // One law — the recorded hot column MUST be the hot letter.
        let toks = metrics_strip();
        let (text, cols) = strip_layout(&toks);
        assert_eq!(cols.len(), toks.len());
        for (i, (start, hot, key)) in cols.iter().enumerate() {
            let t = &toks[i];
            // hot column lands on the token's hotkey letter inside the word
            let ch = text.chars().nth(*hot as usize).unwrap();
            assert_eq!(ch, t.label.chars().nth(t.hot).unwrap(), "tok {i} hot");
            assert_eq!(
                ch.to_ascii_lowercase(),
                key.to_ascii_lowercase(),
                "tok {i}: hot letter must BE the key"
            );
            assert_eq!(text.chars().nth(*start as usize).unwrap(), t.label.chars().next().unwrap());
            assert!(hot >= start && hot - start < t.label.chars().count() as u16);
        }
        // words ascend and never collide (two-space gaps)
        let mut last_end = 0u16;
        for (i, (start, _hot, _)) in cols.iter().enumerate() {
            assert!(*start >= last_end, "tok {i} overlaps");
            last_end = start + toks[i].label.chars().count() as u16 + 2;
        }
        // btop style: NO separate letter prefixes — the strip is words,
        // and the words are EXACTLY `Journal Lanes Endpoint Settings Quit`
        // in order. Endpoint joined by maintainer's explicit word 2026-11-10
        // (t -> Endpoint 'e'); nothing else may creep back unbidden.
        let want: Vec<(&str, char)> = vec![
            ("Journal", 'j'),
            ("Lanes", 'L'),
            ("Endpoint", 'e'),
            ("Settings", 's'),
            ("Quit", 'q'),
        ];
        let got: Vec<(&str, char)> = toks.iter().map(|t| (t.label, t.key)).collect();
        assert_eq!(got, want, "strip drifted");
        assert!(text.contains("Journal") && text.contains("Lanes"));
        assert!(text.contains("Settings") && text.contains("Quit"));
        for gone in ["All/Active", "HF-CLI", "Llama", "Quit+Stop", "GEN", "KV", "GPU", "PROMPT"] {
            assert!(!text.contains(gone), "strip must not carry {gone}");
        }
    }

    #[test]
    fn scale_pos_parse_cols_and_live_row() {
        assert_eq!(ScalePos::parse("left"), ScalePos::Left);
        assert_eq!(ScalePos::parse("off"), ScalePos::Off);
        assert_eq!(ScalePos::parse("both"), ScalePos::Both);
        assert_eq!(ScalePos::parse(""), ScalePos::Right); // default law
        assert_eq!(ScalePos::Both.cols(80), (3, 3));
        assert_eq!(ScalePos::Both.cols(13), (0, 3)); // 13-6=7 < MIN_PLOT_W: RIGHT survives
        assert_eq!(ScalePos::Both.cols(12), (0, 3)); // 12-3=9 still fits the plot
        assert_eq!(ScalePos::Both.cols(10), (0, 0)); // 10-3=7 < 8: ruler loses to the graph
        assert_eq!(ScalePos::Right.cols(11), (0, 3));
        assert_eq!(ScalePos::Right.cols(10), (0, 0));
        assert_eq!(ScalePos::Left.cols(80), (3, 0));
        assert_eq!(ScalePos::Off.cols(80), (0, 0));
        assert_eq!(ScalePos::live_row(1.0, 9), 0);
        assert_eq!(ScalePos::live_row(0.0, 9), 8);
        assert_eq!(ScalePos::live_row(0.5, 9), 4);
        assert_eq!(ScalePos::live_row(2.0, 9), 0); // clamped
    }

    #[test]
    fn scale_is_even_always() {
        // maintainer 2026-11-07 v3: EVEN spacing above all. Quartiles where
        // they rasterize evenly (span % 4 == 0), fifths next (the 0-100
        // graphs absorb those as whole percents), thirds, then half.
        let approx = |a: &[f64], b: &[f64]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
        };
        assert!(approx(&scale_ticks(5, false), &[0.75, 0.5, 0.25])); // span 4
        assert!(approx(&scale_ticks(9, false), &[0.75, 0.5, 0.25])); // span 8
        assert!(approx(&scale_ticks(6, false), &[0.8, 0.6, 0.4, 0.2])); // span 5
        assert!(approx(&scale_ticks(7, false), &[2.0 / 3.0, 1.0 / 3.0])); // span 6
        assert!(approx(&scale_ticks(3, false), &[0.5]));
        assert!(scale_ticks(2, false).is_empty());
        // THE law: whatever height, the chosen set rasterizes uniform
        for h in 3..24u16 {
            let fr = scale_ticks(h, false);
            if fr.len() > 1 {
                assert!(uniform_rows(h, &fr).is_some(), "h={h} got uneven set {fr:?}");
            }
        }
        // three-char labels (maintainer): glyph quartiles / whole percents /
        // k-compressed approximate values — never 25.0, never 2500
        assert_eq!(scale_label(100.0, 0.75, true, false), "\u{00be}");
        assert_eq!(scale_label(100.0, 0.8, true, false), "80");
        assert_eq!(scale_label(5000.0, 0.5, false, false), "~2k"); // maintainer's example
        assert_eq!(scale_label(46.8, 0.5, false, false), "23");
        assert_eq!(scale_label(46000.0, 0.5, false, false), "23k");
        for fixed in [false, true] {
            for h in 2..=24u16 {
                for f in scale_ticks(h, fixed) {
                    assert!(
                        scale_label(9_999.0, f, fixed, false).chars().count() <= 3,
                        "three-char ceiling violated: {:?}",
                        scale_label(9_999.0, f, fixed, false)
                    );
                }
            }
        }
    }

    #[test]
    fn value_pins_above_the_trace_or_takes_the_label_row() {
        // the glance law: one column (the right edge), y rides just above
        // the latest sample; a top-out pushes the number into the label
        // row (area.y), replacing the ceiling — computed by draw_graph via
        // this exact formula (kept here so the rule is TESTED, not vibes)
        let h: u16 = 6;
        let (data_y, label_y) = (11u16, 10u16);
        let row_of = |ln: f64| -> (u16, bool) {
            let ly = ((1.0 - ln) * f64::from(h - 1)).round() as u16;
            let y = if ly <= 1 { label_y } else { data_y + ly - 1 };
            (y, y == label_y)
        };
        assert_eq!(row_of(1.0), (label_y, true), "saturated -> label row");
        assert_eq!(row_of(0.9), (label_y, true));
        assert_eq!(row_of(0.5), (data_y + 2, false), "mid trace: above it");
        assert_eq!(row_of(0.05), (data_y + 4, false));
    }

    #[test]
    fn ceiling_is_a_gutter_tick_at_f_1_0() {
        // T3 law: the ceiling value is a gutter tick at f=1.0 — NOT on
        // the label row, not decorative furniture; it marks the ruler's top
        // line like other scale markers and carries the same dim style.
        let h: u16 = 8;
        let data_h = h - 1; // one row reserved for label
        // f=1.0 should rasterize to data.y (the top gutter row), not area.y
        let fr_top = ((1.0 - 1.0) * f64::from(data_h)).round() as u16;
        assert_eq!(fr_top, 0u16, "f=1.0 must land on the top gutter row");

        // Verify ceiling format is ≤3 chars via scale_label at f=1.0
        let ceil = scale_label(50.0, 1.0, true, false);
        assert!(ceil.chars().count() <= 3, "ceiling label >3 chars: {}", ceil);

        // Integration check: draw_graph must NOT render ceiling on the label row (area.y);
        // instead it renders as a gutter tick at f=1.0. This test exercises draw_graph's
        // rendering path with fixed_max set so a ceiling value exists, and checks that
        // the buffer has no ceiling number on row area.y of the graph panel.
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        use crate::paint::ramps::Ramp;
        use crate::paint::glyphs::Chars;
        use crate::paint::modes::Mode as ColorMode;
        use crate::hist::Ring;
        use crate::engine::leaky::LeakyMax;

        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        let series = lcg_series(60);
        let mut ring = Ring::new(60);
        for v in series { ring.push(v); }
        let mut leaky = LeakyMax::new(0.997);

        terminal.draw(|f| {
            let opts = GraphOpts {
                squish: false, chars: Chars::Block(None), colors: ColorMode::Gradient, ramp: Ramp::Heat,
            };
            let legend = Legend { title: "GEN t/s", parts: vec![Part::Num("avg", 0.0)] };
            use crate::ui::dashboard::draw_graph;
            draw_graph(
                f.buffer_mut(),
                Rect::new(1, 2, 38, h), // area.y=2, graph panel starts here
                &ring, Some(&mut leaky), Some(50.0), &opts, 10, 2000, &legend, None, false, ScalePos::Right, &Theme::console(),
            );
        }).unwrap();

        let buf = terminal.backend().buffer();
        let label_row_y = 2; // area.y
        let max_x = buf.area.width.saturating_sub(1);

        // Check that no ceiling number appears on the label row — scan last few cols
        let has_ceiling_label = (max_x >= 3 && buf.cell((max_x, label_row_y)).unwrap().symbol() != " ") 
            && ("0".contains(buf.cell((max_x, label_row_y)).unwrap().symbol()) || "5".contains(buf.cell((max_x, label_row_y)).unwrap().symbol()));
        assert!(!has_ceiling_label, "ceiling must NOT render on label row area.y={label_row_y}");

        // Check that gutter top row (area.y + 1) has a ceiling tick at the right ruler column
        let gutter_top_row = label_row_y + 1;
        let right_ruler_col = buf.area.width.saturating_sub(3);
        if right_ruler_col < buf.area.width {
            let cell = buf.cell((right_ruler_col, gutter_top_row)).unwrap().symbol();
            assert!(cell == "5" || cell == "0", "ceiling tick at gutter top row (f=1.0) must be visible on right ruler col: got {:?}", cell);
        } else {
            unreachable!("ruler column out of bounds for TestBackend(40,12)");
        }
    }

    /// maintainer 2026-12-04 (t_808f3cfa): the live value must FULLY own its
    /// gutter row. A fixed-scale ceiling label ("100", three chars) sits on
    /// the top data row; a narrower live value landing on that same row used
    /// to leak the ceiling's trailing glyph — GPU% 92 rendered "920". The
    /// erasure pass blanks every cell outside the new label's width, so the
    /// gutter reads "92 " / " 92" and never a third digit.
    #[test]
    fn live_value_fully_overwrites_wider_gutter_content() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        use crate::paint::ramps::Ramp;
        use crate::paint::glyphs::Chars;
        use crate::paint::modes::Mode as ColorMode;
        use crate::hist::Ring;
        use crate::engine::leaky::LeakyMax;

        for pos in [ScalePos::Right, ScalePos::Left, ScalePos::Both] {
            let backend = TestBackend::new(40, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            // fixed_max 100 → ceiling "100" on the top data row; last=92 →
            // live label "92" (two chars), fl=0.92 → live_row lands on the
            // SAME row for data.height 7 — the collision maintainer reported.
            let mut ring = Ring::new(60);
            for _ in 0..59 {
                ring.push(40.0);
            }
            ring.push(92.0);
            let mut leaky = LeakyMax::new(0.997);
            terminal.draw(|f| {
                let opts = GraphOpts {
                    squish: false, chars: Chars::Braille(None), colors: ColorMode::Gradient, ramp: Ramp::Heat,
                };
                let legend = Legend { title: "KV≈ %", parts: vec![Part::Num("avg", 0.0)] };
                draw_graph(
                    f.buffer_mut(),
                    Rect::new(1, 2, 38, 8), // area.y=2 → data.y=3, height 7
                    &ring, Some(&mut leaky), Some(100.0), &opts, 10, 2000, &legend, None, false, pos, &Theme::console(),
                );
            }).unwrap();

            let buf = terminal.backend().buffer();
            let row: u16 = 3; // data.y — ceiling/live collision row
            let g = |x: u16| buf.cell((x, row)).unwrap().symbol().chars().next().unwrap_or(' ');
            if pos != ScalePos::Left {
                // right ruler gutter cols 36..38: exactly "9","2",blank
                assert_eq!(
                    (g(36), g(37), g(38)), ('9', '2', ' '),
                    "pos={pos:?}: live value must blank the ceiling's third glyph"
                );
            }
            if pos != ScalePos::Right {
                // left ruler gutter cols 1..3: exactly blank,"9","2"
                assert_eq!(
                    (g(1), g(2), g(3)), (' ', '9', '2'),
                    "pos={pos:?}: live value must blank the ceiling's first glyph"
                );
            }
        }
    }

    /// Cross-frame erasure at DIRECT buffer reuse (t_808f3cfa, review r2):
    /// ratatui 0.29's `Terminal::draw` RESETS its back buffer before every
    /// draw — consecutive terminal frames can NEVER carry residue (frame B
    /// always starts blank), so a residue test written as two `terminal.draw`
    /// calls is vacuous and passes with the fix deleted. Stale gutter glyphs
    /// reach production only via a REUSED `&mut Buffer` or same-frame widget
    /// overlap, so this test draws TWICE into ONE shared buffer: frame A
    /// paints WIDE labels (~Nk ticks and a three-char live value); frame B
    /// paints narrow digit-only labels whose tick rows sit at the SAME
    /// offsets. Without the pre-draw gutter clear, "k"/"~" from frame A
    /// survive on cells frame B never repaints at full width; after B not one
    /// tilde/k may remain anywhere in the right gutter. The positive control
    /// after draw A proves wide content really was there (mutation-verified:
    /// deleting the pre-draw clear_gutter turns this test RED).
    #[test]
    fn gutter_clears_cross_frame_residue_when_labels_shrink() {
        use crate::paint::ramps::Ramp;
        use crate::paint::glyphs::Chars;
        use crate::paint::modes::Mode as ColorMode;
        use crate::hist::Ring;
        use crate::engine::leaky::LeakyMax;

        let opts = GraphOpts {
            squish: false, chars: Chars::Braille(None), colors: ColorMode::Gradient, ramp: Ramp::Heat,
        };
        let legend = Legend { title: "GEN t/s", parts: vec![Part::Num("avg", 0.0)] };

        // ONE shared buffer + two DIRECT draw_graph calls — the only shape in
        // which cross-frame residue can exist at all (see doc-comment).
        let mut buf = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 40, 12));

        // Frame A: wide auto-scale world — every sample ≥4600, so vmax lands
        // in the thousands and EVERY gutter label is "~Nk"-style (tilde + k).
        let mut ring_a = Ring::new(60);
        for _ in 0..59 {
            ring_a.push(4600.0);
        }
        ring_a.push(4680.0);
        let mut leaky_a = LeakyMax::new(0.997);
        draw_graph(
            &mut buf, Rect::new(1, 2, 38, 8),
            &ring_a, Some(&mut leaky_a), None, &opts, 10, 2000, &legend, None, false, ScalePos::Right, &Theme::console(),
        );

        // Positive control: frame A's wide world really did paint tilde/k
        // glyphs in the right gutter (cols 36..38) — proves residue exists
        // to be cleared without guessing exact tick rows/widths.
        let wide = |b: &ratatui::buffer::Buffer| -> usize {
            let mut n = 0;
            for y in 3..10u16 {
                for x in 36..=38u16 {
                    let c = b.cell((x, y)).unwrap().symbol();
                    if c.contains('~') || c.contains('k') { n += 1; }
                }
            }
            n
        };
        assert!(wide(&buf) >= 2, "frame A must paint wide ~Nk glyphs in the gutter");

        // Frame B: small world — every sample ≈23, so vmax stays in the
        // tens and EVERY label is plain digits. Nothing in frame B repaints
        // frame A's tilde/k footprints at full width; drawing into the SAME
        // buffer exposes any cell the pre-draw clear missed.
        let mut ring_b = Ring::new(60);
        for _ in 0..59 {
            ring_b.push(23.0);
        }
        ring_b.push(23.4);
        let mut leaky_b = LeakyMax::new(0.997);
        draw_graph(
            &mut buf, Rect::new(1, 2, 38, 8),
            &ring_b, Some(&mut leaky_b), None, &opts, 10, 2000, &legend, None, false, ScalePos::Right, &Theme::console(),
        );

        // Global sweep: not one tilde/k survives anywhere in the right gutter.
        for y in 3..10u16 {
            for x in 36..=38u16 {
                let c = buf.cell((x, y)).unwrap().symbol();
                assert!(!c.contains('~') && !c.contains('k'), "frame-A glyph {:?} survived at ({x},{y})", c);
            }
        }
    }

    /// `off` removes the ruler AND the live value alike: no border glyph and
    /// — since braille/block ink never writes ASCII digits and the legend
    /// rides row area.y — not a single digit in the data rows. The Right
    /// render of the SAME data is the positive control proving digits (and
    /// the border) are present there.
    #[test]
    fn scale_off_removes_ruler_and_live_value() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        use crate::paint::ramps::Ramp;
        use crate::paint::glyphs::Chars;
        use crate::paint::modes::Mode as ColorMode;
        use crate::hist::Ring;
        use crate::engine::leaky::LeakyMax;

        let render = |pos: ScalePos| {
            let backend = TestBackend::new(40, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            let opts = GraphOpts {
                squish: false, chars: Chars::Braille(None), colors: ColorMode::Gradient, ramp: Ramp::Heat,
            };
            let legend = Legend { title: "KV≈ %", parts: vec![Part::Num("avg", 0.0)] };
            let mut ring = Ring::new(60);
            for _ in 0..59 {
                ring.push(40.0);
            }
            ring.push(92.0);
            let mut leaky = LeakyMax::new(0.997);
            terminal.draw(|f| {
                draw_graph(
                    f.buffer_mut(),
                    Rect::new(1, 2, 38, 8),
                    &ring, Some(&mut leaky), Some(100.0), &opts, 10, 2000, &legend, None, false, pos, &Theme::console(),
                );
            }).unwrap();
            terminal.backend().buffer().clone()
        };

        let scan = |buf: &ratatui::buffer::Buffer| -> (usize, bool) {
            let mut digits = 0;
            let mut border = false;
            for y in 3..10u16 {
                for x in 1..39u16 {
                    let c = buf.cell((x, y)).unwrap().symbol();
                    if c.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
                        digits += 1;
                    }
                    if c == "\u{2502}" {
                        border = true;
                    }
                }
            }
            (digits, border)
        };

        let (off_digits, off_border) = scan(&render(ScalePos::Off));
        assert_eq!(off_digits, 0, "scale=off must leave no ruler/live digit in the data rows");
        assert!(!off_border, "scale=off must not draw the gutter border either");

        let (on_digits, on_border) = scan(&render(ScalePos::Right));
        assert!(on_digits > 0, "positive control: the Right ruler must paint digits");
        assert!(on_border, "positive control: the Right ruler must paint its border");
    }

    fn lcg_series(count: usize) -> Vec<f64> {
        let mut val = 42u32;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            val = val.wrapping_mul(1103515245).wrapping_add(12345) & 0x7FFFFFFF;
            out.push((val as f64) / (0x7FFFFFFF as f64) * 100.0);
        }
        out
    }

}

#[derive(Clone)]
pub struct DashRow {
    /// LANES, ACT, PROMPT, TOTAL, GEN, CACHE (context occupancy), HIT (prompt-cache hit), CTX, ACCEPT
    pub cells: [String; 9],
}

fn truncate_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "\u{2026}".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('\u{2026}');
    out
}

/// Optimal, natural-resizing column widths + column spacing for the LANES
/// table. Metric columns size to max(header, baseline, live content) so live
/// values like `1+1` or `610.4t/s` never clip; when horizontal space
/// tightens, `LANES` (model name) absorbs the squeeze first, then column
/// spacing drops from 2 to 1 before metric columns are trimmed.
pub fn lanes_table_layout(rows: &[DashRow], inner_w: u16) -> ([u16; 9], u16) {
    const METRIC_FLOOR: [u16; 9] = [0, 4, 7, 6, 7, 6, 4, 4, 7];
    const MIN_LANE_COMFY: u16 = 12;
    const MIN_LANE_HARD: u16 = 5; // "LANES".len()

    let mut content_w = [0u16; 9];
    for r in rows {
        for (i, c) in r.cells.iter().enumerate() {
            content_w[i] = content_w[i].max(c.chars().count() as u16);
        }
    }

    let mut widths = [0u16; 9];
    let mut hdr_w = [0u16; 9];
    for i in 0..9 {
        hdr_w[i] = TABLE_HEADER[i].chars().count() as u16;
    }
    for i in 1..9 {
        widths[i] = hdr_w[i].max(METRIC_FLOOR[i]).max(content_w[i]);
    }
    let desired_lane = hdr_w[0].max(content_w[0]) + 1;
    let metric_sum: u16 = widths[1..9].iter().sum();

    let mut spacing: u16 = if inner_w < MIN_LANE_COMFY + metric_sum + 8 * 2 {
        1
    } else {
        2
    };

    let avail_lane = inner_w.saturating_sub(metric_sum + 8 * spacing);
    if avail_lane >= desired_lane {
        widths[0] = desired_lane;
        return (widths, spacing);
    }
    if avail_lane >= MIN_LANE_HARD {
        widths[0] = avail_lane;
        return (widths, spacing);
    }

    // Ultra-narrow terminal: keep spacing=1, clamp LANES to 5, and trim
    // metric padding down toward actual header/content minimums, then 1.
    spacing = 1;
    widths[0] = MIN_LANE_HARD;
    let mut excess = (widths[0] + metric_sum + 8 * spacing).saturating_sub(inner_w);
    if excess > 0 {
        for i in 1..9 {
            let floor = hdr_w[i].max(content_w[i]);
            if widths[i] > floor && excess > 0 {
                let cut = (widths[i] - floor).min(excess);
                widths[i] -= cut;
                excess -= cut;
            }
        }
    }
    while excess > 0 {
        let mut trimmed = false;
        for i in (1..9).rev() {
            if widths[i] > 1 && excess > 0 {
                widths[i] -= 1;
                excess -= 1;
                trimmed = true;
            }
        }
        if !trimmed {
            break;
        }
    }
    (widths, spacing)
}

/// C2 (id:9893f8): the sandwiched 1-row hardware strip. It sits between
/// the upper inference graphs (GEN/PROMPT/KV) and the lower GPU/APU + MEM
/// graphs, and ONLY for local targets — a remote LAN target over HTTP
/// must never have this machine's silicon masquerade as its own, so the
/// caller passes `None` there and the row is not reserved at all.
///
/// Layout law (maintainer 2026-12-15): the strip is a fixed row BELOW the graphs
/// window and ABOVE the journal pane — it never scrolls with the content,
/// and `dash_avail_h` charges its row exactly once, so it never steals from
/// a pane's 3-row minimum.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HwStrip {
    /// device label; empty = the backend names nothing
    pub device: String,
    /// P-State / DPM label ("P0", "P1", ...)
    pub pstate: Option<String>,
    /// dedicated VRAM (used, total) GiB
    pub vram: Option<(f64, f64)>,
    /// unified/host RAM (used, total) GiB — shown as UMA when VRAM is None
    pub ram: Option<(f64, f64)>,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
    /// true = power_w is the ~W estimator (never painted as a measurement)
    pub power_estimated: bool,
    pub power_cap_w: Option<f64>,
    /// fan duty % — omitted from the row when None
    pub fan_pct: Option<f64>,
    /// Some(true) paints the throttle badge; None = driver said nothing
    pub throttle: Option<bool>,
    /// maintainer 2026-12-15 — density inversion. `false` while the GPU/APU graph
    /// is ON: the graph legend owns every data point and this row keeps the
    /// device name only. `true` while the graph is OFF: this row folds the
    /// whole sheet into one line — power included, so it lives in exactly
    /// one place either way.
    pub dense: bool,
    /// folded graph data (dense rows only) — core clock (cur, max) MHz
    pub clk: Option<(f64, Option<f64>)>,
    /// folded graph data (dense rows only) — GPU%/APU% current value
    pub apu_pct: Option<f64>,
    /// panel word the apu% chip rides ("APU" on AMD, "GPU" on NVIDIA) so
    /// the chip matches the pane title of the active backend
    pub apu_label: &'static str,
    /// folded graph data (dense rows only) — DRAM bandwidth GB/s
    pub dram_gbs: Option<f64>,
    /// Track C4: true when this strip comes from remote `/metrics` HW telemetry.
    pub remote: bool,
    /// Track C3: optional MoE expert residency `(vram_pct, degraded)`.
    /// `None` on dense models — 100% hidden when absent.
    pub moe: Option<(f64, bool)>,
    /// id:16e43e: optional sustained monotonic VRAM growth rate (GiB/hr).
    /// `None` when steady/idle — 100% hidden unless triggered.
    pub vram_growth_gib_hr: Option<f64>,
    /// id:fa7237: optional bounded GGUF header estimate badge (strictly labeled `est wt ...`).
    /// `None` when no local `.gguf` model path is known or parsing fails.
    pub gguf_est: Option<String>,
}

/// The strip is exactly one row when shown, zero when hidden.
pub fn hw_strip_h(show: bool) -> u16 {
    if show {
        1
    } else {
        0
    }
}

/// cur/max MHz legend cell: one number when the max is unknown, equal
/// clocks collapse to the single value (`1600/1600` reads as a bug).
pub fn fmt_clk(cur: f64, max: Option<f64>) -> String {
    match max {
        Some(m) if (m - cur).abs() >= 0.5 => format!("{cur:.0}/{m:.0}MHz"),
        Some(m) => format!("{m:.0}MHz"),
        None => format!("{cur:.0}MHz"),
    }
}

/// The strip as (text, style) segments, built in painted order. The
/// caller joins them with a dim " · " and `put`s them — `put` clips at
/// the row's right edge, so a narrow terminal truncates instead of
/// corrupting the next pane.
pub fn hw_strip_segments(s: &HwStrip, theme: &Theme) -> Vec<(String, Style)> {
    let mut segs: Vec<(String, Style)> = Vec::new();
    let push = |segs: &mut Vec<(String, Style)>, text: String, st: Style| {
        if !text.is_empty() {
            segs.push((text, st));
        }
    };
    if !s.device.is_empty() {
        push(&mut segs, s.device.clone(), Style::default().fg(theme.fg_bright));
    }
    if s.remote {
        push(&mut segs, "(remote)".to_string(), Style::default().fg(theme.dim));
    }
    if let Some((pct, degraded)) = s.moe {
        let color = if degraded { theme.warn } else { theme.fg_bright };
        push(
            &mut segs,
            format!("EXP {pct:.0}% vram"),
            Style::default().fg(color),
        );
    }
    if let Some(rate) = s.vram_growth_gib_hr {
        push(
            &mut segs,
            format!("VRAM +{rate:.1}GiB/h"),
            Style::default().fg(theme.warn),
        );
    }
    if let Some(ref est) = s.gguf_est {
        push(&mut segs, est.clone(), Style::default().fg(theme.dim));
    }
    // maintainer 2026-12-15 — density inversion: graph ON keeps the device name
    // only (the graph legend owns the data points); graph OFF folds the
    // whole sheet into this one line.
    if !s.dense {
        return segs;
    }
    if let Some(p) = &s.pstate {
        push(&mut segs, p.clone(), Style::default().fg(theme.fg_bright));
    }
    let (mem_label, mem) = match (s.vram, s.ram) {
        (Some(v), _) => ("VRAM", Some(v)),
        (None, Some(r)) => ("UMA", Some(r)),
        (None, None) => ("", None),
    };
    if let Some((u, t)) = mem {
        let frac = if t > 0.0 { u / t } else { 0.0 };
        push(
            &mut segs,
            format!("{mem_label} {u:.1}/{t:.1}GiB"),
            Style::default().fg(heat4(frac, theme)),
        );
    }
    if let Some(tc) = s.temp_c {
        push(
            &mut segs,
            format!("{tc:.0}\u{00b0}C"),
            Style::default().fg(heat4(temp_frac(tc), theme)),
        );
    }
    if let Some(w) = s.power_w {
        let frac = match s.power_cap_w {
            Some(cap) if cap > 0.0 => Some(w / cap),
            _ => None,
        };
        let st = match frac {
            Some(f) => Style::default().fg(heat4(f, theme)),
            None => Style::default().fg(theme.fg_bright),
        };
        let txt = match (s.power_estimated, s.power_cap_w) {
            (true, Some(cap)) => format!("~{w:.0}W/{cap:.0}W"),
            (true, None) => format!("~{w:.0}W"),
            (false, Some(cap)) => format!("{w:.0}W/{cap:.0}W"),
            (false, None) => format!("{w:.0}W"),
        };
        push(&mut segs, txt, st);
    }
    if let Some((c, mx)) = s.clk {
        let frac = match mx {
            Some(m) if m > 0.0 => (c / m).clamp(0.0, 1.0),
            _ => 0.0,
        };
        push(
            &mut segs,
            format!("clk {}", fmt_clk(c, mx)),
            Style::default().fg(heat4(frac, theme)),
        );
    }
    if let Some(a) = s.apu_pct {
        push(
            &mut segs,
            format!("{} {a:.0}%", s.apu_label),
            Style::default().fg(heat4((a / 100.0).clamp(0.0, 1.0), theme)),
        );
    }
    if let Some(g) = s.dram_gbs {
        push(&mut segs, format!("DRAM {g:.1}GB/s"), Style::default().fg(theme.fg_bright));
    }
    if let Some(f) = s.fan_pct {
        push(&mut segs, format!("Fan {f:.0}%"), Style::default().fg(theme.fg_bright));
    }
    if s.throttle == Some(true) {
        push(
            &mut segs,
            "\u{25b2}THROTTLE".to_string(),
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        );
    }
    segs
}

/// Paint the strip on ONE row; `put`-clipped, so any width >= 1 is safe.
fn draw_hw_strip(buf: &mut Buffer, area: Rect, s: &HwStrip, theme: &Theme) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let right = area.x + area.width;
    let mut x = area.x + 1;
    let segs = hw_strip_segments(s, theme);
    for (i, (text, st)) in segs.iter().enumerate() {
        if i > 0 {
            put(buf, x, area.y, right, " \u{00b7} ", dim(theme));
            x += 3;
        }
        put(buf, x, area.y, right, text, *st);
        x += text.chars().count() as u16;
    }
}

/// B4: journal pane render input; `lines`/`scroll` mirror the pane state.
pub struct JournalPane<'a> {
    pub lines: &'a std::collections::VecDeque<ratatui::text::Line<'static>>,
    pub scroll: usize,
}

/// Journal sizing law (tiers: four / max) with scaling-priority: `four`
/// keeps a FIXED 4 display-row count; `max` (and legacy `ten`) fills all
/// available space (`screen_h - 5 - graphs_min`) with no fixed 10-row cap.
/// The pane truncates to whatever fits and hides below two honest rows.
/// The journal flexes and hides BEFORE graphs lose their minimums. The pane
/// hides below a 24-row screen (small-window law). A remote-LAN target
/// passes "off" here unless an explicit --log-file / "log_file" feeds the
/// pane — local journalctl must never masquerade as the remote host's
/// journal.
pub fn journal_pane_h(screen_h: u16, mode: &str, graphs_min: u16) -> u16 {
    if screen_h < 24 || mode == "off" {
        return 0;
    }
    // header + footer + 3-row table stub must survive
    let cap = screen_h.saturating_sub(5 + graphs_min);
    let (want, min_ok) = match mode {
        "four" => (4u16, 2u16),
        "max" | "ten" => (cap, 2u16),
        _ => (0, 0),
    };
    if want == 0 {
        return 0;
    }
    let want = want.min(cap);
    if want < min_ok {
        return 0;
    }
    want
}

/// Fixed chrome the dashboard always reserves: the hotkey strip. C2
/// (id:9893f8) moved the LANES table to the top of the body with its own
/// content-driven height — the table's rows come out of `graph_layout`,
/// not out of chrome. maintainer 2026-12-15: the hardware strip left the
/// sandwich and became a fixed row BELOW the graphs window (`dash_avail_h`
/// charges it once), so it never scrolls with the content.
pub const CHROME_H: u16 = 1;

/// The graphs+table area after chrome + journal pane + hardware strip —
/// ONE law shared by the widget and the wheel/hit mirrors in main (drift =
/// wheel pans the wrong band; the B4 mirror trap). maintainer 2026-12-15: the
/// strip row now sits BELOW the graphs window, so its row is charged here
/// exactly once instead of being carved out of the window interior.
pub fn dash_avail_h(body_h: u16, pane_h: u16, strip_h: u16) -> u16 {
    body_h.saturating_sub(CHROME_H + pane_h + strip_h)
}

/// Graphs block rect inside the (already side-margin'd) body. C2: the
/// LANES table sits ABOVE the graphs (top of the body), so the graphs
/// start `table_h` rows below the body top; the 1-row hardware strip,
/// when shown, is a row INSIDE the graphs window (see `hw_strip_h`), not
/// extra chrome.
pub fn graphs_rect(body: Rect, table_h: u16, h: u16) -> Rect {
    Rect {
        x: body.x,
        y: body.y + table_h,
        width: body.width,
        height: h,
    }
}

/// Journal pane rect: bottom-anchored above the 1-row hotkey strip; the
/// SAME function feeds the widget paint and the wheel/hit mirror in main
/// (drift = wheel pans the wrong band; the B4 mirror trap). None = hidden.
pub fn journal_pane_rect(area: Rect, pane_h: u16) -> Option<Rect> {
    if pane_h == 0 {
        return None;
    }
    Some(Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2).max(1),
        y: area.y + area.height.saturating_sub(1 + pane_h),
        height: pane_h,
    })
}

/// The three reorderable sections of the metrics screen (maintainer 2026-12-15:
/// the Settings layout-order list moves them with j/k/J/K). The device row
/// rides with Graphs; the header and the hotkey strip never move.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Lanes,
    Graphs,
    Journal,
}
impl Section {
    pub const DEFAULT_ORDER: [Section; 3] =
        [Section::Lanes, Section::Graphs, Section::Journal];
    pub fn name(self) -> &'static str {
        match self {
            Section::Lanes => "lanes",
            Section::Graphs => "graphs",
            Section::Journal => "journal",
        }
    }
    pub fn parse(s: &str) -> Option<Section> {
        match s {
            "lanes" => Some(Section::Lanes),
            "graphs" => Some(Section::Graphs),
            "journal" => Some(Section::Journal),
            _ => None,
        }
    }
}

/// Single-source section stack: the three blocks lay out top→bottom in the
/// configured order (heights come from the existing laws: table_h, graph_h
/// plus the glued strip row, pane_h). Hidden sections (height 0) claim
/// nothing. The DEFAULT order reproduces the classic rects EXACTLY: table
/// on top, graphs + strip under it, journal above the footer row — the
/// B2/G1 sums make the stack land where the bottom-anchor did.
pub fn sections_rects(
    body: Rect,
    table_h: u16,
    graph_h: u16,
    strip_h: u16,
    pane_h: u16,
    order: &[Section; 3],
) -> (Option<Rect>, Rect, Option<Rect>) {
    let mut y = body.y;
    let mut lanes = None;
    let mut graphs = Rect { x: body.x, y, width: body.width, height: 0 };
    let mut journal = None;
    for s in order {
        match s {
            Section::Lanes => {
                if table_h > 0 {
                    lanes = Some(Rect { x: body.x, y, width: body.width, height: table_h });
                    y += table_h;
                }
            }
            Section::Graphs => {
                graphs = Rect { x: body.x, y, width: body.width, height: graph_h };
                y += graph_h.saturating_add(strip_h);
            }
            Section::Journal => {
                if pane_h > 0 {
                    journal =
                        Some(Rect { x: body.x, y, width: body.width, height: pane_h });
                    y += pane_h;
                }
            }
        }
    }
    (lanes, graphs, journal)
}

/// maintainer 2026-12-16: the four graph panes, reorderable as a stack via the
/// Settings Graph-order list. `id()` indexes the vis/sizes/legend arrays
/// (0 GEN, 1 PROMPT, 2 KV, 3 GPU/APU+MEM) — hotkeys and size toggles stay
/// bound to the graph, the LIST only decides where it lands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphKind {
    Gen,
    Prompt,
    Kv,
    Gpu,
}
impl GraphKind {
    pub const DEFAULT_ORDER: [GraphKind; 4] =
        [GraphKind::Gen, GraphKind::Prompt, GraphKind::Kv, GraphKind::Gpu];
    pub fn id(self) -> usize {
        match self {
            GraphKind::Gen => 0,
            GraphKind::Prompt => 1,
            GraphKind::Kv => 2,
            GraphKind::Gpu => 3,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            GraphKind::Gen => "gen",
            GraphKind::Prompt => "prompt",
            GraphKind::Kv => "kv",
            GraphKind::Gpu => "gpu",
        }
    }
    pub fn parse(s: &str) -> Option<GraphKind> {
        match s {
            "gen" => Some(GraphKind::Gen),
            "prompt" => Some(GraphKind::Prompt),
            "kv" => Some(GraphKind::Kv),
            "gpu" => Some(GraphKind::Gpu),
            _ => None,
        }
    }
}

/// G2: a bottom-strip hotkey token in btop style — the hotkey letter
/// rides INSIDE the word (accented like the graph-title letters), so the
/// strip stays compact. The whole word is the mouse target; clicking it
/// IS pressing it. Lowercase graph letters cycle the pane size,
/// Shift/uppercase toggles visibility.
#[derive(Clone, Copy)]
pub struct StripTok {
    pub label: &'static str,
    pub hot: usize, // index of the hotkey char inside label
    pub key: char,
}

/// G2 law, maintainer pass 2026-11-07: the main strip carries exactly the page
/// words `Journal  Lanes  Settings  Quit` — graph letters, HF-CLI and the
/// Llama page are off the strip (undocumented keys are cataloged in
/// help.md, not painted on the chrome). The letter still rides INSIDE the
/// word; the whole word is the mouse target; clicking it IS pressing it.
pub fn metrics_strip() -> Vec<StripTok> {
    vec![
        StripTok { label: "Journal", hot: 0, key: 'j' },
        StripTok { label: "Lanes", hot: 0, key: 'L' },
        StripTok { label: "Endpoint", hot: 0, key: 'e' },
        StripTok { label: "Settings", hot: 0, key: 's' },
        StripTok { label: "Quit", hot: 0, key: 'q' },
    ]
}

/// The strip text plus, per token, the word-start COLUMN, the hotkey
/// letter's column and its key — one source feeding both the widget
/// paint and the mouse hit map (drift = dead clicks).
pub fn strip_layout(toks: &[StripTok]) -> (String, Vec<(u16, u16, char)>) {
    let mut s = String::from(" ");
    let mut cols: Vec<(u16, u16, char)> = Vec::new();
    for t in toks {
        let start = s.chars().count() as u16;
        s.push_str(t.label);
        s.push_str("  ");
        cols.push((start, start + t.hot as u16, t.key));
    }
    (s, cols)
}

pub fn strip_text(toks: &[StripTok]) -> String {
    strip_layout(toks).0
}

pub struct DashboardWidget<'a> {
    pub hotkeys: &'a str,
    /// G2: styled hotkey tokens (letters carry the graph-title accent and
    /// are the mouse targets); empty = render `hotkeys` plain-dim.
    pub hotkey_toks: &'a [StripTok],
    pub opts: GraphOpts,
    pub tick: u64,
    /// scrape interval ms — forwarded to every panel (squish quantum law)
    pub tick_ms: u64,
    pub gen: &'a Ring,
    pub gen_leaky: &'a mut LeakyMax,
    pub gen_legend: Legend<'a>,
    /// lane-focus seam (experiment): rides GEN *and* PROMPT panels — the
    /// switch column is a property of the lane history, not of one graph.
    pub seam: Option<usize>,
    pub prompt: &'a Ring,
    pub prompt_leaky: &'a mut LeakyMax,
    pub prompt_legend: Legend<'a>,
    pub kv: &'a Ring,
    pub kv_legend: Legend<'a>,
    /// id:7bb368: optional multi-slot KV data for dual-mode rendering
    /// (side-by-side split or stacked multi-color). `None` preserves the
    /// single-slot KV graph bit-for-bit.
    pub kv_multi: Option<KvMulti<'a>>,
    pub apu: &'a Ring,
    pub apu_legend: Legend<'a>,
    /// v0.7.1: standalone GPU/MEM bandwidth ring + legend rendered
    /// horizontally next to the GPU/APU graph in slot 3 when `gpu_mem`
    /// and `gpu_graph` are both on.
    pub apu_mem: Option<(&'a Ring, Legend<'a>)>,
    /// C2 (id:9893f8): the 1-row hardware strip sandwiched between the
    /// inference graphs and the GPU/MEM graphs. None = hidden AND the row
    /// is not reserved — the remote-LAN law (local GPU telemetry must
    /// never masquerade as the remote host) passes None.
    pub hw_strip: Option<HwStrip>,
    /// C2: remote-LAN target without a --log-file override — the Journal
    /// strip word is painted fully dim (hint only, no local stream).
    pub journal_dim: bool,
    /// gpu_graph option: off removes the panel entirely ().
    /// visibility for [GEN, PROMPT, KV, GPU/APU]
    pub vis: [bool; 4],
    /// G1: per-graph display size (replaces the old B5 half booleans)
    pub sizes: [PaneSize; 4],
    /// B2: pane scroll offset (rows) when the graphs area is squeezed
    /// below the content minimum; clamped to max_scroll at draw.
    pub graph_scroll: u16,
    /// lanes table visibility (metrics.lanes != off); false = no table drawn
    pub show_lanes: bool,
    /// B4: journal lower pane (None = hidden). Lines come from the pane's
    /// own LogState; scroll is independent of the full-screen journal.
    pub journal: Option<JournalPane<'a>>,
    /// pane height already computed against the live screen (0 hides)
    pub journal_h: u16,
    pub rows: Vec<DashRow>,
    /// where the scale ruler lives (metrics.scale)
    pub scale: ScalePos,
    /// vertical stack order of the lanes table, the graphs (with the
    /// device row) and the journal pane (Settings list; default = classic)
    pub section_order: [Section; 3],
    /// stack order of the four graphs inside the graph block (Settings
    /// Graph-order list; default = GEN→PROMPT→KV→GPU)
    pub graph_order: [GraphKind; 4],
}

/// where the three-column scale ruler lives (metrics.scale, maintainer
/// 2026-11-07). RIGHT is the house default; the ruler and the live value
/// that rides it are one object — `off` removes both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalePos {
    Right,
    Left,
    Both,
    Off,
}

impl ScalePos {
    pub fn parse(s: &str) -> Self {
        match s {
            "left" => Self::Left,
            "both" => Self::Both,
            "off" => Self::Off,
            _ => Self::Right,
        }
    }
    /// (left, right) gutter columns; each gutter is 3 wide and refuses to
    /// squeeze the plot below MIN_PLOT_W — a legible graph outranks its
    /// ruler. When only one side fits, the DEFAULT (right) survives first.
    pub fn cols(self, pane_w: u16) -> (u16, u16) {
        const G: u16 = 3;
        const MIN_PLOT_W: u16 = 8;
        let (l, r) = match self {
            Self::Left => (G, 0),
            Self::Right => (0, G),
            Self::Both => (G, G),
            Self::Off => (0, 0),
        };
        if pane_w.saturating_sub(l + r) < MIN_PLOT_W {
            if r > 0 && pane_w.saturating_sub(r) >= MIN_PLOT_W {
                (0, r)
            } else if l > 0 && pane_w.saturating_sub(l) >= MIN_PLOT_W {
                (l, 0)
            } else {
                (0, 0)
            }
        } else {
            (l, r)
        }
    }
    /// row of the live value inside the gutter: fraction 1.0 sits on the
    /// TOP data row, 0.0 on the bottom (mirrors the tick row math)
    pub fn live_row(f: f64, height: u16) -> u16 {
        let h = height.max(1);
        ((1.0 - f.clamp(0.0, 1.0)) * f64::from(h - 1)).round() as u16
    }
}

/// id:7bb368: display mode for multi-slot KV graphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KvMode {
    #[default]
    Auto,
    Split,
    Stacked,
    Single,
}

impl KvMode {
    pub fn parse(s: &str) -> Self {
        match s {
            "split" => Self::Split,
            "stacked" => Self::Stacked,
            "single" => Self::Single,
            _ => Self::Auto,
        }
    }
}

/// id:7bb368: per-slot KV rings passed to `DashboardWidget` for dual-mode rendering.
#[derive(Clone, Copy)]
pub struct KvMulti<'a> {
    pub mode: KvMode,
    /// Per-slot occupancy rings (`0..=100%` against each slot's own `n_ctx`).
    pub slot_rings: &'a [Ring],
    /// Per-slot share rings (`0..=100%` against `sum(n_ctx)`).
    pub share_rings: &'a [Ring],
    /// True when the engine reports static-split partitions.
    pub static_split: bool,
}

/// id:7bb368: split the KV slot horizontally into `n` equal rects separated by
/// `GPU_SPLIT_GAP`. Returns `None` if `n` is outside `2..=4` or the pane is too narrow.
pub fn split_kv_slot(area: Rect, n: usize) -> Option<Vec<Rect>> {
    if !(2..=4).contains(&n) || area.height == 0 {
        return None;
    }
    let gaps = GPU_SPLIT_GAP * (n as u16 - 1);
    if area.width < gaps {
        return None;
    }
    let usable = area.width - gaps;
    let base_w = usable / n as u16;
    if base_w < GPU_SPLIT_MIN_HALF_W {
        return None;
    }
    let rem = usable % n as u16;
    let mut out = Vec::with_capacity(n);
    let mut x = area.x;
    for i in 0..n {
        let w = base_w + if (i as u16) < rem { 1 } else { 0 };
        out.push(Rect {
            x,
            y: area.y,
            width: w,
            height: area.height,
        });
        x += w + GPU_SPLIT_GAP;
    }
    Some(out)
}

fn kv_slot_color(idx: usize, theme: &Theme) -> Color {
    match idx % 4 {
        0 => theme.ok,
        1 => theme.accent,
        2 => theme.warn,
        _ => theme.fg_bright,
    }
}

/// id:7bb368: stacked multi-color KV graph. Each vertical column stacks the
/// per-slot share rings bottom-to-top using distinct theme colors so total
/// height equals the aggregate KV% while each slot's share stays visible.
fn draw_kv_stacked(
    buf: &mut Buffer,
    area: Rect,
    share_rings: &[Ring],
    scale: ScalePos,
    single: bool,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lasts: Vec<f64> = share_rings
        .iter()
        .map(|r| r.last_value().unwrap_or(0.0).clamp(0.0, 100.0))
        .collect();
    let total_last: f64 = lasts.iter().sum::<f64>().min(100.0);
    let breakdown = lasts
        .iter()
        .enumerate()
        .map(|(i, v)| format!("S{i} {v:.1}%"))
        .collect::<Vec<_>>()
        .join(" + ");
    let title = format!("KV {total_last:.1}% ({breakdown})");
    // Draw legend row (clipped cleanly to area.width)
    let right = area.x + area.width;
    let mut lx = area.x + 1;
    let prefix = format!("KV {total_last:.1}% (");
    let acc = accent_index("KV");
    for (j, ch) in prefix.chars().enumerate() {
        let st = if Some(j) == acc {
            Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg_bright)
        };
        put(buf, lx, area.y, right, &ch.to_string(), st);
        lx += 1;
    }
    for (i, v) in lasts.iter().enumerate() {
        if i > 0 {
            put(buf, lx, area.y, right, " + ", dim(theme));
            lx += 3;
        }
        let seg = format!("S{i} {v:.1}%");
        put(
            buf,
            lx,
            area.y,
            right,
            &seg,
            Style::default().fg(kv_slot_color(i, theme)),
        );
        lx += seg.chars().count() as u16;
    }
    put(buf, lx, area.y, right, ")", dim(theme));
    let _ = title;

    if single || area.height <= 1 {
        return;
    }
    let data = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    let (lc, rc) = scale.cols(area.width);
    let plot = Rect {
        x: area.x + lc,
        width: area.width.saturating_sub(lc + rc).max(1),
        ..data
    };
    let pw = plot.width as usize;
    let ph = plot.height as usize;
    if pw == 0 || ph == 0 {
        return;
    }
    let series: Vec<Vec<f64>> = share_rings.iter().map(|r| r.values()).collect();
    let max_len = series.iter().map(|v| v.len()).max().unwrap_or(0);
    let start = max_len.saturating_sub(pw);
    let n_cols = max_len.saturating_sub(start).min(pw);
    let col_offset = pw.saturating_sub(n_cols);
    for c in 0..n_cols {
        let sample_idx = start + c;
        let x = plot.x + (col_offset + c) as u16;
        // Accumulate cumulative share in rows (bottom = 0, top = ph)
        let mut cum_pct = 0.0f64;
        for (si, s) in series.iter().enumerate() {
            let val = s.get(sample_idx).copied().unwrap_or(0.0).max(0.0);
            if val <= 0.0 {
                continue;
            }
            let prev_pct = cum_pct;
            cum_pct = (cum_pct + val).min(100.0);
            let y_bot = ((prev_pct / 100.0) * ph as f64).floor() as usize;
            let y_top = ((cum_pct / 100.0) * ph as f64).ceil() as usize;
            let y_top = y_top.min(ph);
            let color = kv_slot_color(si, theme);
            for row_from_bot in y_bot..y_top {
                let y = plot.y + (ph - 1 - row_from_bot) as u16;
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_char('\u{2588}')
                        .set_style(Style::default().fg(color));
                }
            }
        }
    }
    // Simple ruler border + floor "0" for active gutters
    for side_left in [true, false] {
        let active = (side_left && lc > 0) || (!side_left && rc > 0);
        if !active {
            continue;
        }
        let gx = if side_left {
            area.x
        } else {
            area.x + area.width.saturating_sub(3)
        };
        let bx = if side_left {
            area.x + 2
        } else {
            area.x + area.width.saturating_sub(3)
        };
        clear_gutter(buf, gx, data.y, data.bottom(), 3, theme);
        if area.width >= 4 {
            for y in data.y..data.bottom() {
                if let Some(c) = buf.cell_mut((bx, y)) {
                    c.set_char('\u{2502}').set_style(dim(theme));
                }
            }
        }
        put(
            buf,
            bx,
            data.bottom().saturating_sub(1),
            bx + if side_left { 1 } else { 2 },
            "0",
            dim(theme),
        );
    }
}

/// Horizontal gap (in columns) between the left GPU/APU graph and right
/// GPU/MEM graph when slot 3 is split.
pub const GPU_SPLIT_GAP: u16 = 1;
/// Minimum width of each half-pane so at least one 3-col scale ruler and an
/// 8-col plot (`ScalePos::cols` MIN_PLOT_W) still fit without collapsing.
pub const GPU_SPLIT_MIN_HALF_W: u16 = 11;
/// Minimum total slot-3 width required to split horizontally.
pub const GPU_SPLIT_MIN_W: u16 = GPU_SPLIT_MIN_HALF_W * 2 + GPU_SPLIT_GAP;

/// Split slot 3 horizontally into `(left, right)` rects separated by
/// `GPU_SPLIT_GAP` columns. Odd widths split symmetrically around the 1-col
/// gap (`79 -> 39 + 1 + 39`); even widths hand the extra column to the left
/// GPU/APU graph (`78 -> 39 + 1 + 38`). Returns `None` when the slot is too
/// narrow (`< GPU_SPLIT_MIN_W`) or has zero height, so callers fall back to
/// a full-width GPU/APU panel.
pub fn split_gpu_slot(area: Rect) -> Option<(Rect, Rect)> {
    if area.width < GPU_SPLIT_MIN_W || area.height == 0 {
        return None;
    }
    let left_w = area.width / 2;
    let right_w = area.width - left_w - GPU_SPLIT_GAP;
    let left = Rect { x: area.x, y: area.y, width: left_w, height: area.height };
    let right = Rect {
        x: area.x + left_w + GPU_SPLIT_GAP,
        y: area.y,
        width: right_w,
        height: area.height,
    };
    Some((left, right))
}

/// maintainer 2026-12-15: minimum comfortable width of a single-row micro-spark;
/// the data points trim to keep it. Any spark at all needs 4 columns.
pub const SPARK_MIN_W: u16 = 8;
/// measure a legend row without drawing it — mirrors `draw_legend`'s exact
/// advance (1 gutter + title + one space everywhere, one space after every
/// label and every value).
fn legend_width(lg: &Legend) -> u16 {
    let mut w = 1 + lg.title.chars().count() as u16 + 1;
    for p in &lg.parts {
        let (label, text) = match p {
            Part::Num(n, v) => (*n, format!("{v:.1}")),
            Part::Pct(n, v) => (*n, format!("{v:.0}%")),
            Part::Raw(n, t) => (*n, t.clone()),
            Part::RawHeat(n, t, _) => (*n, t.clone()),
        };
        w += label.chars().count() as u16 + 1 + text.chars().count() as u16 + 1;
    }
    w
}
// args mirror Graph's own field set — splitting further only obscures it.
#[allow(clippy::too_many_arguments)]
fn draw_graph(
    buf: &mut Buffer,
    area: Rect,
    hist: &Ring,
    leaky: Option<&mut LeakyMax>,
    fixed_max: Option<f64>,
    opts: &GraphOpts,
    tick: u64,
    tick_ms: u64,
    legend: &Legend,
    seam_back: Option<usize>,
    single: bool,
    scale: ScalePos,
    theme: &Theme,
) {
    if single || area.height <= 1 {
        // G1 single line: legend left, braille sparkline trailing right.
        // maintainer 2026-12-15: the micro graph feeds FIRST — reserve the
        // spark's floor columns and trim the data points tail-first until
        // the curve fits (a long GPU% legend must never starve the left
        // half of a split GPU/MEM single row).
        let mut lg = Legend { title: legend.title, parts: legend.parts.clone() };
        while !lg.parts.is_empty()
            && area.width.saturating_sub(legend_width(&lg) + 2) < SPARK_MIN_W
        {
            lg.parts.pop();
        }
        let lw = draw_legend(buf, area, &lg, theme);
        let sw = area.width.saturating_sub(lw + 2);
        if sw >= 4 {
            let _ = Graph {
                hist,
                opts: opts.clone(),
                tick,
                tick_ms,
                leaky,
                fixed_max,
                seam_back: None,
            }
            .render_spark_themed(
                Rect {
                    x: area.x + lw + 1,
                    y: area.y,
                    width: sw,
                    height: 1,
                },
                buf,
                theme,
            );
        }
        return;
    }
    // dedicated label row (maintainer 2026-11-07): NAME ... rule ... ceiling.
    // The graph body keeps the rest of the box; data can never cover the
    // numbers because it now lives strictly BELOW the label row.
    let data = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    let (lc, rc) = scale.cols(area.width);
    // ink discipline (maintainer 2026-11-07): the plot never reaches a gutter
    // column — the ruler owns its three columns outright.
    let plot = Rect {
        x: area.x + lc,
        width: area.width.saturating_sub(lc + rc).max(1),
        ..data
    };
    let st = Graph {
        hist,
        opts: opts.clone(),
        tick,
        tick_ms,
        leaky,
        fixed_max,
        seam_back,
    }
    .render_stats_themed(plot, buf, theme);
    let _lw = draw_legend(buf, area, legend, theme);

    // GUTTERS (maintainer 2026-11-07 v4): the static three-column ruler of v3,
    // now POSITIONABLE via metrics.scale (right default). The border rule
    // lives on the gutter column ADJACENT to the plot (left ruler: area.x+2,
    // right ruler: area.x+w-3); tick digits align to it and BREAK it at
    // three chars (no fourth column is spent on the line). Even vertical
    // spacing comes from scale_ticks. Data never enters a gutter: the plot
    // rect fed render_stats above is inset by exactly these columns.
    // fixed-fraction scale ticks (CTMR 2026-11-07): every fraction is a dim cell in
    // the gutter; the ceiling number (f=1.0) rides alongside them on the top data row —
    // NOT on the label line, not decorative furniture; it marks the ruler's top tick mark.
    let fr = scale_ticks(data.height, fixed_max.is_some());
    let mut ticks: Vec<(u16, String)> = Vec::new();
    let mut seen_rows: Vec<u16> = Vec::new();
    for f in fr {
        let r =
            data.y + ((1.0 - f) * f64::from(data.height.saturating_sub(1))).round() as u16;
        if seen_rows.contains(&r) {
            continue; // dedupe: one label per row, never collide
        }
        seen_rows.push(r);
        ticks.push((r, scale_label(st.vmax, f, fixed_max.is_some(), st.log_scale)));
    }
    // ceiling as a gutter tick at f=1.0 (T3 law)
    if let Some(ceiling) = fixed_max {
        let r_ceil = data.y; // top row: fraction 1.0 maps to offset 0 from top
        if !seen_rows.contains(&r_ceil) {
            seen_rows.push(r_ceil);
            ticks.push((r_ceil, scale_label(ceiling, 1.0, true, false)));
        }
    }

    // live value (maintainer 2026-11-07 v4): RETIRED from riding the trace — it
    // now lives IN the ruler and moves up and down the three-column space
    // with the current value, formatted by the very scale_label the ticks
    // use (same three-char law), coloured by heat like the old cursor.
    // It draws LAST, so it wins its row over any tick digit outright;
    // `both` shows it on both rulers; `off` removes ruler and value alike.
    let live = if st.last > 0.0 {
        let fl = if st.log_scale && st.vmax > 0.0 {
            ((1.0 + st.last).ln() / (1.0 + st.vmax).ln()).clamp(0.0, 1.0)
        } else {
            (st.last / st.vmax.max(f64::EPSILON)).clamp(0.0, 1.0)
        };
        Some((
            data.y + ScalePos::live_row(fl, data.height),
            scale_label(st.vmax, fl, fixed_max.is_some(), st.log_scale),
        ))
    } else {
        None
    };
    for side_left in [true, false] {
        let active = (side_left && lc > 0) || (!side_left && rc > 0);
        if !active {
            continue;
        }
        let bx = if side_left {
            area.x + 2
        } else {
            area.x + area.width.saturating_sub(3)
        };
        // Erase the full three-column gutter span BEFORE any content (maintainer
        // 2026-12-04): every cell here is repainted this frame anyway, so a
        // blank pass removes cross-frame residue (a live value that moved off
        // a row, vmax/tick labels that shrank) without touching the plot —
        // `off` leaves nothing to clear because no side is active.
        let gx = if side_left {
            area.x
        } else {
            area.x + area.width.saturating_sub(3)
        };
        clear_gutter(buf, gx, data.y, data.bottom(), 3, theme);
        if area.width >= 4 {
            // vertical border down the ruler column (row 0 belongs to the title)
            for y in (area.y + 1)..data.bottom() {
                if let Some(c) = buf.cell_mut((bx, y)) {
                    c.set_char('\u{2502}').set_style(dim(theme));
                }
            }
        }
        // digits align to the border and break it at three chars; the
        // right ruler mirrors (digits run OUTWARD from the border)
        for (r, t) in &ticks {
            let w = t.chars().count() as u16;
            if side_left {
                put(buf, bx + 1 - w, *r, bx + 1, t, dim(theme));
            } else {
                put(buf, bx, *r, bx + w, t, dim(theme));
            }
        }
        if side_left {
            put(buf, bx, data.bottom().saturating_sub(1), bx + 1, "0", dim(theme));
        } else {
            put(buf, bx, data.bottom().saturating_sub(1), bx + 2, "0", dim(theme));
        }
        if let Some((y, t)) = &live {
            let w = t.chars().count() as u16;
            let ln = st.columns.last().copied().unwrap_or(0.0);
            let style = Style::default().fg(heat(ln, theme));
            if side_left {
                put(buf, bx + 1 - w, *y, bx + 1, t, style);
                // v4 law executed literally: the live value WINS ITS ROW —
                // blank the gutter columns left of a narrower label so no
                // same-frame wider glyph leaks through (the fixed-scale
                // ceiling "100" under a 2-char KV/GPU live value rendered
                // "870"/"920" for maintainer). Never touches the border column
                // or anything outside this side's three columns.
                let left_end = (bx + 1).saturating_sub(w);
                clear_gutter(buf, area.x, *y, *y + 1, left_end.saturating_sub(area.x), theme);
            } else {
                put(buf, bx, *y, bx + w, t, style);
                // Mirror for the right ruler: blank the columns right of the label.
                let right_end = (area.x + area.width).saturating_sub(bx + w);
                clear_gutter(buf, bx + w, *y, *y + 1, right_end, theme);
            }
        }
    }

}

impl Widget for DashboardWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_themed(area, buf, &Theme::console());
    }
}

impl DashboardWidget<'_> {
    pub fn render_themed(self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        // margins: banner/graphs/table sit inside a 1-col side
        // margin; the footer strip is full width.
        let body = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2).max(1),
            ..area
        };
        // G1: table height is CONTENT-driven, capped at 60%; graphs own
        // the rest. One shared geometry law (dash_avail_h / graphs_rect /
        // journal_pane_rect) feeds the widget AND the wheel/hit mirrors.
        let pane_h = self
            .journal
            .as_ref()
            .map(|_| self.journal_h)
            .unwrap_or(0);
        // maintainer 2026-12-15: the device row is a FIXED line BELOW the graphs
        // window — dash_avail_h charges its row once, so it never steals
        // from a pane's minimum and never scrolls with the content.
        let strip_h = hw_strip_h(self.hw_strip.is_some());
        let avail = dash_avail_h(area.height, pane_h, strip_h);
        // maintainer 2026-12-16: the graph stack walks the configured order
        // (Settings Graph-order list); heights use the same permutation.
        let vidx: Vec<usize> = self
            .graph_order
            .iter()
            .map(|g| g.id())
            .filter(|i| self.vis[*i])
            .collect();
        let min_graph = graphs_min(&self.vis, &self.sizes);
        // B2: two regimes. Roomy: the table takes its content want and
        // the graphs own the rest (weighted by pane size, GEN outranks).
        // Squeezed (avail < min + stub): graphs keep the minimum they can,
        // the table shrinks to a stub, and the overflow becomes scrollable
        // pane content instead of crushing panels below 3 rows.
        let (content_h, table_h, graph_h) = graph_layout(
            avail,
            self.rows.len() as u16,
            min_graph,
            self.show_lanes,
        );
        let max_scroll = content_h.saturating_sub(graph_h);
        let scroll = self.graph_scroll.min(max_scroll);

        // C2 order under the header bar (maintainer 2026-12-15): LANES table
        // (top, grows down), graphs window, the device row directly below
        // it, journal pane below that, hotkey strip last (full width).
        // maintainer 2026-12-15: the stack order comes from the config (the
        // Settings layout-order list); the DEFAULT order is pixel-identical
        // to the classic table→graphs→journal law.
        let (lanes_r, graphs_r, pane_r) =
            sections_rects(body, table_h, graph_h, strip_h, pane_h, &self.section_order);
        let table_r = match lanes_r {
            Some(r) => r,
            None => Rect::ZERO,
        };

        // Graph panels (#mts-graphs, 1fr each): stacked, apu panel
        // removed entirely when the option is off.
        let gh = graph_heights(content_h, &self.vis, &self.sizes, &self.graph_order);
        // G1: only VISIBLE graphs stack, weighted by pane size (single =
        // one sparkline row; full/half share the rest 2:1).
        // B2 pane window: panels stack in content space; the window shows
        // a slice that the wheel scrolls (scroll==0 -> identical to the
        // classic layout, so roomy frames never change).
        let win_end = graphs_r.y + graph_h;
        let mut gy = graphs_r.y;
        for (i, &gi) in vidx.iter().enumerate() {
            let mut r = Rect { x: graphs_r.x, y: gy.saturating_sub(scroll), width: graphs_r.width, height: gh[i] };
            gy += gh[i];
            if r.y >= win_end {
                continue;
            }
            if r.y < graphs_r.y {
                let skip = graphs_r.y - r.y;
                r.y = graphs_r.y;
                r.height = r.height.saturating_sub(skip);
            }
            if r.height == 0 {
                continue;
            }
            let single = self.sizes[gi] == PaneSize::Single;
            match gi {
                0 => draw_graph(
                    buf,
                    r,
                    self.gen,
                    Some(self.gen_leaky),
                    None,
                    &self.opts,
                    self.tick,
                    self.tick_ms,
                    &self.gen_legend,
                    self.seam,
                    single,
                    self.scale,
                    theme,
                ),
                1 => draw_graph(
                    buf,
                    r,
                    self.prompt,
                    Some(self.prompt_leaky),
                    None,
                    &self.opts,
                    self.tick,
                    self.tick_ms,
                    &self.prompt_legend,
                    self.seam,
                    single,
                    self.scale,
                    theme,
                ),
                2 => {
                    if let Some(km) = self.kv_multi.as_ref().filter(|k| k.slot_rings.len() >= 2) {
                        let n = km.slot_rings.len();
                        let want_split = match km.mode {
                            KvMode::Split => true,
                            KvMode::Auto => km.static_split && (2..=4).contains(&n),
                            KvMode::Stacked | KvMode::Single => false,
                        };
                        if matches!(km.mode, KvMode::Single) {
                            draw_graph(
                                buf,
                                r,
                                self.kv,
                                None,
                                Some(100.0),
                                &self.opts,
                                self.tick,
                                self.tick_ms,
                                &self.kv_legend,
                                None,
                                single,
                                self.scale,
                                theme,
                            );
                        } else if want_split {
                            if let Some(rects) = split_kv_slot(r, n) {
                                for (si, sr) in rects.iter().enumerate() {
                                    let val = km.slot_rings[si].last_value().unwrap_or(0.0);
                                    let title_owned = format!("KV S{si} {val:.1}%");
                                    let lg = Legend {
                                        title: &title_owned,
                                        parts: Vec::new(),
                                    };
                                    draw_graph(
                                        buf,
                                        *sr,
                                        &km.slot_rings[si],
                                        None,
                                        Some(100.0),
                                        &self.opts,
                                        self.tick,
                                        self.tick_ms,
                                        &lg,
                                        None,
                                        single,
                                        self.scale,
                                        theme,
                                    );
                                    if si + 1 < rects.len() {
                                        clear_gutter(
                                            buf,
                                            sr.right(),
                                            r.y,
                                            r.bottom(),
                                            GPU_SPLIT_GAP,
                                            theme,
                                        );
                                    }
                                }
                            } else {
                                draw_kv_stacked(
                                    buf,
                                    r,
                                    km.share_rings,
                                    self.scale,
                                    single,
                                    theme,
                                );
                            }
                        } else {
                            draw_kv_stacked(buf, r, km.share_rings, self.scale, single, theme);
                        }
                    } else {
                        draw_graph(
                            buf,
                            r,
                            self.kv,
                            None,
                            Some(100.0),
                            &self.opts,
                            self.tick,
                            self.tick_ms,
                            &self.kv_legend,
                            None,
                            single,
                            self.scale,
                            theme,
                        );
                    }
                }
                _ => {
                    if let (Some((mem_ring, mem_legend)), Some((left, right))) =
                        (self.apu_mem.as_ref(), split_gpu_slot(r))
                    {
                        draw_graph(
                            buf,
                            left,
                            self.apu,
                            None,
                            Some(100.0),
                            &self.opts,
                            self.tick,
                            self.tick_ms,
                            &self.apu_legend,
                            None,
                            single,
                            self.scale,
                            theme,
                        );
                        clear_gutter(buf, left.right(), r.y, r.bottom(), GPU_SPLIT_GAP, theme);
                        draw_graph(
                            buf,
                            right,
                            mem_ring,
                            None,
                            Some(100.0),
                            &self.opts,
                            self.tick,
                            self.tick_ms,
                            mem_legend,
                            None,
                            single,
                            self.scale,
                            theme,
                        );
                    } else {
                        draw_graph(
                            buf,
                            r,
                            self.apu,
                            None,
                            Some(100.0),
                            &self.opts,
                            self.tick,
                            self.tick_ms,
                            &self.apu_legend,
                            None,
                            single,
                            self.scale,
                            theme,
                        );
                    }
                }
            }
        }

        // maintainer 2026-12-15 — the device label line: a fixed row BELOW the
        // graphs window and ABOVE the journal pane. It sits outside the
        // window clip (`win_end`), so a scrolled graph block can never
        // hide it, and it never scrolls with the content.
        if strip_h > 0 {
            if let Some(s) = self.hw_strip.as_ref() {
                draw_hw_strip(
                    buf,
                    Rect {
                        x: graphs_r.x,
                        y: graphs_r.y + graph_h,
                        width: graphs_r.width,
                        height: strip_h,
                    },
                    s,
                    theme,
                );
            }
        }

        // Rounded-box table (#mts-table { border: round }; columns
        // LANES ACT PROMPT t/s TOTAL GEN t/s KV≈% CACHE CTX ACCEPT). LANES sizes
        // to content — fixed full-width stretch was the "bare" tell.
        let inner_w = table_r.width.saturating_sub(2);
        let (col_w, col_spacing) = lanes_table_layout(&self.rows, inner_w);
        let inner_h = table_h.saturating_sub(2) as usize;
        // R8: the header is the only non-lane inner row; lanes get the rest.
        let rows: Vec<Row> = self
            .rows
            .iter()
            .take(inner_h.saturating_sub(1))
            .map(|r| {
                let mut cells = r.cells.clone();
                cells[0] = truncate_ellipsis(&cells[0], col_w[0] as usize);
                Row::new(cells.into_iter().map(Cell::from)).style(Style::default().fg(theme.fg))
            })
            .collect();
        let table = Table::new(
            rows,
            col_w.map(Constraint::Length),
        )
        .header(
            Row::new(TABLE_HEADER.iter().map(|h| h.to_string())).style(Style::default().fg(theme.fg_bright).add_modifier(Modifier::BOLD)),
        )
        .column_spacing(col_spacing);
        if self.show_lanes && table_h > 0 {
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border))
                .render(table_r, buf);
        }
        // Journal pane: bare wrapped rows (the banner line was cut —
        // every pane row shows log now; the strip word marks the pane).
        // Fixed-height tail: the four/ten tiers show exactly journal_h
        // wrapped display rows (R1 soft-wrap, styles ride the fold).
        if let (Some(pr), Some(jp)) = (pane_r, self.journal.as_ref()) {
            if pr.height > 0 {
                crate::ui::logs::render_tail(
                    buf,
                    pr.x,
                    pr.y,
                    pr.width,
                    pr.height,
                    jp.lines,
                    jp.scroll,
                );
            }
        }
        if self.show_lanes && table_h > 0 {
            let inner = Rect {
                x: table_r.x + 1,
                y: table_r.y + 1,
                width: table_r.width.saturating_sub(2),
                height: table_r.height.saturating_sub(2),
            };
            table.render(inner, buf);
        }

        // G2 hotkey strip (btop style): the hotkey letter rides inside
        // each word in the graph-title yellow; the whole word is the
        // mouse target. Token columns match strip_layout so the hit map
        // in main lands exactly on the words.
        let strip_r = Rect {
            y: area.y + area.height.saturating_sub(1),
            width: area.width,
            height: 1,
            ..area
        };
        if self.hotkey_toks.is_empty() {
            Paragraph::new(self.hotkeys).style(dim(theme)).render(strip_r, buf);
        } else {
            let right = strip_r.x + strip_r.width;
            let mut x = strip_r.x + 1;
            for t in self.hotkey_toks {
                let chars: Vec<char> = t.label.chars().collect();
                // C2 remote law: the Journal word is a hint, not a live
                // stream — fully dim (no accent letter) until an explicit
                // --log-file feeds it.
                let word_dim = self.journal_dim && t.label == "Journal";
                for (i, ch) in chars.iter().enumerate() {
                    let st = if i == t.hot && !word_dim {
                        Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
                    } else {
                        dim(theme)
                    };
                    put(buf, x, strip_r.y, right, &ch.to_string(), st);
                    x += 1;
                }
                x += 2; // two-space gap between tokens
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fmt_v;
    use super::fmt_rate;
    use super::TABLE_HEADER;

    // Golden values taken from 's own rules —
    // the boundaries are the interesting part (99.5/999.5 round UP into
    // the next format tier, and 0 is bare "0" not "0.0").
    #[test]
    fn fmt_tiers() {
        assert_eq!(fmt_v(0.0), "0");
        assert_eq!(fmt_v(-0.0), "0");
        assert_eq!(fmt_v(3.24), "3.2");
        assert_eq!(fmt_v(9.94), "9.9");
        assert_eq!(fmt_v(9.95), "9.9"); // 9.95 is 9.949999.. in binary — IEEE754 agrees
        assert_eq!(fmt_v(75.0), "75.0");
        assert_eq!(fmt_v(99.4), "99.4");
        assert_eq!(fmt_v(99.5), "100");
        assert_eq!(fmt_v(100.0), "100");
        assert_eq!(fmt_v(999.4), "999");
        assert_eq!(fmt_v(999.5), "1.0k");
        assert_eq!(fmt_v(1234.0), "1.2k");
    }

    #[test]
    fn fmt_rate_carries_the_unit() {
        assert_eq!(fmt_rate(0.0), "\u{2014}");
        assert_eq!(fmt_rate(-1.0), "\u{2014}"); // guards NaN-free dashes for idle
        assert_eq!(fmt_rate(45.23), "45.2t/s");
        assert_eq!(fmt_rate(999.4), "999t/s");
        assert_eq!(fmt_rate(999.5), "1.0kt/s"); // kt/s tier for prompt-rate numbers
        assert_eq!(fmt_rate(1240.0), "1.2kt/s");
    }

    #[test]
    fn lanes_header_words_maintainer_2026_11_09() {
        assert_eq!(
            TABLE_HEADER,
            ["LANES", "ACT", "PROMPT", "TOTAL", "GEN", "CACHE", "HIT", "CTX", "ACCEPT"]
        );
    }

    #[test]
    fn lanes_layout_expands_for_queued_act_and_eats_model_first() {
        use super::{lanes_table_layout, truncate_ellipsis, DashRow};
        let rows = vec![DashRow {
            cells: [
                "Qwen3-Coder-30B-A3B-Instruct-Q4_K_M".into(),
                "1+1".into(),
                "610.4t/s".into(),
                "12.3k 45%".into(),
                "123.4t/s".into(),
                "33.0%".into(),
                "82%".into(),
                "256k".into(),
                "71%".into(),
            ],
        }];
        // Wide terminal: every metric fits unclipped and LANES fits full model name + 1
        let (w_wide, sp_wide) = lanes_table_layout(&rows, 140);
        assert_eq!(sp_wide, 2);
        assert_eq!(w_wide[1], 4); // "ACT" / "1+1"
        assert_eq!(w_wide[2], 8); // "610.4t/s"
        assert_eq!(w_wide[3], 9); // "12.3k 45%"
        assert_eq!(w_wide[4], 8); // "123.4t/s"
        assert_eq!(w_wide[0], 36);

        // Tighter terminal: LANES shrinks first, metrics stay 100% intact
        let (w_mid, sp_mid) = lanes_table_layout(&rows, 85);
        assert_eq!(sp_mid, 2);
        assert_eq!(&w_mid[1..9], &w_wide[1..9]);
        assert!(w_mid[0] < w_wide[0] && w_mid[0] >= 12);
        assert!(truncate_ellipsis(&rows[0].cells[0], w_mid[0] as usize).ends_with('\u{2026}'));

        // Very narrow: spacing drops to 1 before metrics are touched
        let (w_tight, sp_tight) = lanes_table_layout(&rows, 70);
        assert_eq!(sp_tight, 1);
        assert_eq!(&w_tight[1..9], &w_wide[1..9]);
    }
}

#[cfg(test)]
mod theme_dashboard_tests {
    use super::*;
    use crate::paint::glyphs::Chars;
    use crate::paint::modes::Mode;
    use crate::paint::ramps::Ramp;

    #[test]
    fn dashboard_widget_applies_solar_and_forrest_across_chrome() {
        let mut gen = Ring::new(32);
        let mut prompt = Ring::new(32);
        let mut kv = Ring::new(32);
        let mut apu = Ring::new(32);
        for _ in 0..8 {
            gen.push(55.0);
            prompt.push(420.0);
            kv.push(45.0);
            apu.push(80.0);
        }
        let area = Rect::new(0, 0, 96, 26);
        for theme in [Theme::solar(), Theme::forrest()] {
            let mut gl = LeakyMax::new(0.997);
            let mut pl = LeakyMax::new(0.997);
            let toks = metrics_strip();
            let (stext, _) = strip_layout(&toks);
            let wdg = DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
                seam: None,
                hotkeys: &stext,
                hotkey_toks: &toks,
                show_lanes: true,
                opts: GraphOpts {
                    chars: Chars::Braille(None),
                    colors: Mode::Gradient,
                    ramp: Ramp::Heat,
                    squish: false,
                },
                tick: 4,
                tick_ms: 1000,
                gen: &gen,
                gen_leaky: &mut gl,
                gen_legend: Legend { title: "GEN t/s", parts: vec![Part::Num("avg", 55.0)] },
                prompt: &prompt,
                prompt_leaky: &mut pl,
                prompt_legend: Legend { title: "PROMPT t/s", parts: vec![Part::Num("avg", 420.0)] },
                kv: &kv,
                kv_legend: Legend { title: "KV≈ %", parts: vec![Part::Pct("hit", 85.0)] },
                kv_multi: None,
                apu: &apu,
                apu_legend: Legend { title: "GPU %", parts: vec![Part::Raw("clk", "2400MHz".into())] },
                apu_mem: None,
                rows: vec![DashRow {
                    cells: ["model-c", "1", "420t/s", "256", "55.0t/s", "45.0%", "85%", "256k", "72%"]
                        .map(String::from),
                }],
                hw_strip: None,
                journal_dim: false,
                vis: [true; 4],
                sizes: [PaneSize::Full; 4],
                graph_scroll: 0,
                journal: None,
                journal_h: 0,
                scale: ScalePos::Right,
            };
            let mut buf = Buffer::empty(area);
            buf.set_style(area, Style::default().fg(theme.fg).bg(theme.bg));
            wdg.render_themed(area, &mut buf, &theme);

            // Background carries theme.bg everywhere
            assert_eq!(buf[(0, 0)].bg, theme.bg);
            // Hotkey strip hot letter uses theme.accent
            let strip_y = area.height - 1;
            assert_eq!(buf[(1, strip_y)].fg, theme.accent);
            // No hardcoded ANSI Blue/Yellow/DarkGray leaks
            for y in 0..area.height {
                for x in 0..area.width {
                    let fg = buf[(x, y)].fg;
                    assert!(
                        !matches!(fg, Color::Blue | Color::Yellow | Color::DarkGray),
                        "hardcoded color {fg:?} leaked at ({x},{y}) in theme {}",
                        theme.name
                    );
                }
            }
        }
    }

    #[test]
    fn split_gpu_slot_geometry_even_odd_and_min_width() {
        assert_eq!(split_gpu_slot(Rect::new(1, 10, 0, 5)), None);
        assert_eq!(split_gpu_slot(Rect::new(1, 10, 40, 0)), None);
        assert_eq!(split_gpu_slot(Rect::new(1, 10, GPU_SPLIT_MIN_W - 1, 5)), None);

        // Minimum split width (23): 11 + 1 gap + 11
        let (l, r) = split_gpu_slot(Rect::new(1, 10, GPU_SPLIT_MIN_W, 5)).unwrap();
        assert_eq!(l, Rect::new(1, 10, 11, 5));
        assert_eq!(r, Rect::new(13, 10, 11, 5));

        // Odd width (79): symmetric 39 + 1 + 39
        let (l, r) = split_gpu_slot(Rect::new(1, 10, 79, 5)).unwrap();
        assert_eq!(l, Rect::new(1, 10, 39, 5));
        assert_eq!(r, Rect::new(41, 10, 39, 5));
        assert_eq!(l.width + GPU_SPLIT_GAP + r.width, 79);

        // Even width (78): extra column goes to left GPU/APU graph (39 + 1 + 38)
        let (l, r) = split_gpu_slot(Rect::new(1, 10, 78, 5)).unwrap();
        assert_eq!(l, Rect::new(1, 10, 39, 5));
        assert_eq!(r, Rect::new(41, 10, 38, 5));
        assert_eq!(l.width + GPU_SPLIT_GAP + r.width, 78);
    }

    fn row_text(buf: &Buffer, y: u16, x0: u16, x1: u16) -> String {
        (x0..x1)
            .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
            .collect()
    }

    #[test]
    fn slot3_renders_two_standalone_graphs_when_gpu_mem_on() {
        let mut gen = Ring::new(32);
        let mut prompt = Ring::new(32);
        let mut kv = Ring::new(32);
        let mut apu = Ring::new(32);
        let mut apu_mem = Ring::new(32);
        for _ in 0..12 {
            gen.push(55.0);
            prompt.push(420.0);
            kv.push(45.0);
            apu.push(80.0);
            apu_mem.push(64.0);
        }
        let area = Rect::new(0, 0, 80, 26); // body width = 78 -> left 39, gap 1, right 38
        for theme in [Theme::console(), Theme::solar(), Theme::forrest()] {
            let mut gl = LeakyMax::new(0.997);
            let mut pl = LeakyMax::new(0.997);
            let toks = metrics_strip();
            let (stext, _) = strip_layout(&toks);
            let wdg = DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
                seam: None,
                hotkeys: &stext,
                hotkey_toks: &toks,
                show_lanes: false,
                opts: GraphOpts {
                    chars: Chars::Braille(None),
                    colors: Mode::Gradient,
                    ramp: Ramp::Heat,
                    squish: false,
                },
                tick: 4,
                tick_ms: 2000,
                gen: &gen,
                gen_leaky: &mut gl,
                gen_legend: Legend { title: "GEN t/s", parts: vec![Part::Num("avg", 55.0)] },
                prompt: &prompt,
                prompt_leaky: &mut pl,
                prompt_legend: Legend { title: "PROMPT t/s", parts: vec![Part::Num("avg", 420.0)] },
                kv: &kv,
                kv_legend: Legend { title: "KV≈ %", parts: vec![Part::Pct("hit", 85.0)] },
                kv_multi: None,
                apu: &apu,
                apu_legend: Legend { title: "GPU %", parts: vec![Part::Raw("clk", "2400MHz".into())] },
                apu_mem: Some((
                    &apu_mem,
                    Legend { title: "MEM %", parts: vec![Part::Raw("dram", "163.8GB/s".into())] },
                )),
                rows: Vec::new(),
                hw_strip: None,
                journal_dim: false,
                vis: [true; 4],
                sizes: [PaneSize::Full; 4],
                graph_scroll: 0,
                journal: None,
                journal_h: 0,
                scale: ScalePos::Right,
            };
            let mut buf = Buffer::empty(area);
            buf.set_style(area, Style::default().fg(theme.fg).bg(theme.bg));
            wdg.render_themed(area, &mut buf, &theme);

            // Locate slot 3's legend row (holds both GPU % on left and MEM % on right)
            let slot3_y = (0..area.height)
                .find(|&y| row_text(&buf, y, 0, area.width).contains("MEM %"))
                .expect("MEM % standalone graph title must render");
            let full_row = row_text(&buf, slot3_y, 0, area.width);
            assert!(full_row.contains("GPU %"), "missing GPU % on left half: {full_row:?}");
            assert!(full_row.contains("dram"), "missing dram on right half: {full_row:?}");
            assert!(!full_row.contains("mem "), "redundant mem% label must not appear: {full_row:?}");

            // 1-col gap at x = 1 + 39 = 40 must stay blank across the entire slot height.
            let slot_end_y = area.height - 1; // strip row
            for y in slot3_y..slot_end_y {
                assert_eq!(buf[(40, y)].symbol(), " ", "gap col 40 dirty at row {y}");
            }
            // Both halves carry independent right rulers (ceiling "100" at top
            // data row, floor "0" at bottom data row, plus distinct live values
            // 80 on left vs 64 on right).
            assert_eq!(row_text(&buf, slot3_y + 1, 37, 40), "100");
            assert_eq!(row_text(&buf, slot3_y + 1, 76, 79), "100");
            assert_eq!(row_text(&buf, slot_end_y - 1, 37, 40), "0  ");
            assert_eq!(row_text(&buf, slot_end_y - 1, 76, 79), "0  ");
            let left_gutter: String = (slot3_y + 1..slot_end_y)
                .map(|y| row_text(&buf, y, 37, 40))
                .collect::<Vec<_>>()
                .join("|");
            let right_gutter: String = (slot3_y + 1..slot_end_y)
                .map(|y| row_text(&buf, y, 76, 79))
                .collect::<Vec<_>>()
                .join("|");
            assert!(left_gutter.contains("80"), "left ruler missing live 80: {left_gutter}");
            assert!(right_gutter.contains("64"), "right ruler missing live 64: {right_gutter}");
            // No hardcoded Color::Magenta overlay leaks anywhere.
            for y in 0..area.height {
                for x in 0..area.width {
                    assert_ne!(buf[(x, y)].fg, Color::Magenta, "magenta overlay leaked at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn slot3_full_width_when_gpu_mem_off_and_hidden_when_gpu_graph_off() {
        let mut gen = Ring::new(16);
        let mut prompt = Ring::new(16);
        let mut kv = Ring::new(16);
        let mut apu = Ring::new(16);
        let mut apu_mem = Ring::new(16);
        for _ in 0..8 {
            gen.push(50.0);
            prompt.push(100.0);
            kv.push(30.0);
            apu.push(75.0);
            apu_mem.push(40.0);
        }
        let area = Rect::new(0, 0, 80, 26);
        let theme = Theme::console();
        let toks = metrics_strip();
        let (stext, _) = strip_layout(&toks);

        // 1) gpu_mem off (apu_mem: None), gpu_graph on -> full width GPU %
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let wdg_off = DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
            seam: None,
            hotkeys: &stext,
            hotkey_toks: &toks,
            show_lanes: false,
            opts: GraphOpts { chars: Chars::Braille(None), colors: Mode::Gradient, ramp: Ramp::Heat, squish: false },
            tick: 1,
            tick_ms: 2000,
            gen: &gen,
            gen_leaky: &mut gl,
            gen_legend: Legend { title: "GEN t/s", parts: vec![] },
            prompt: &prompt,
            prompt_leaky: &mut pl,
            prompt_legend: Legend { title: "PROMPT t/s", parts: vec![] },
            kv: &kv,
            kv_legend: Legend { title: "KV≈ %", parts: vec![] },
            kv_multi: None,
            apu: &apu,
            apu_legend: Legend { title: "GPU %", parts: vec![] },
            apu_mem: None,
            rows: Vec::new(),
            hw_strip: None,
            journal_dim: false,
            vis: [true; 4],
            sizes: [PaneSize::Full; 4],
            graph_scroll: 0,
            journal: None,
            journal_h: 0,
            scale: ScalePos::Right,
        };
        let mut buf_off = Buffer::empty(area);
        wdg_off.render_themed(area, &mut buf_off, &theme);
        let all_off: String = (0..area.height).map(|y| row_text(&buf_off, y, 0, area.width)).collect::<Vec<_>>().join("\n");
        assert!(all_off.contains("GPU %"));
        assert!(!all_off.contains("MEM %"));
        // Single full-width graph has no middle ruler at col 37.
        let gpu_y = (0..area.height).find(|&y| row_text(&buf_off, y, 0, area.width).contains("GPU %")).unwrap();
        assert_ne!(buf_off[(37, gpu_y + 1)].symbol(), "\u{2502}");

        // 2) gpu_graph off (vis[3] = false) -> whole slot hidden even if apu_mem is Some
        let mut gl2 = LeakyMax::new(0.997);
        let mut pl2 = LeakyMax::new(0.997);
        let wdg_hidden = DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
            seam: None,
            hotkeys: &stext,
            hotkey_toks: &toks,
            show_lanes: false,
            opts: GraphOpts { chars: Chars::Braille(None), colors: Mode::Gradient, ramp: Ramp::Heat, squish: false },
            tick: 1,
            tick_ms: 2000,
            gen: &gen,
            gen_leaky: &mut gl2,
            gen_legend: Legend { title: "GEN t/s", parts: vec![] },
            prompt: &prompt,
            prompt_leaky: &mut pl2,
            prompt_legend: Legend { title: "PROMPT t/s", parts: vec![] },
            kv: &kv,
            kv_legend: Legend { title: "KV≈ %", parts: vec![] },
            kv_multi: None,
            apu: &apu,
            apu_legend: Legend { title: "GPU %", parts: vec![] },
            apu_mem: Some((&apu_mem, Legend { title: "MEM %", parts: vec![] })),
            rows: Vec::new(),
            hw_strip: None,
            journal_dim: false,
            vis: [true, true, true, false],
            sizes: [PaneSize::Full; 4],
            graph_scroll: 0,
            journal: None,
            journal_h: 0,
            scale: ScalePos::Right,
        };
        let mut buf_hidden = Buffer::empty(area);
        wdg_hidden.render_themed(area, &mut buf_hidden, &theme);
        let all_hidden: String = (0..area.height).map(|y| row_text(&buf_hidden, y, 0, area.width)).collect::<Vec<_>>().join("\n");
        assert!(!all_hidden.contains("GPU %"));
        assert!(!all_hidden.contains("MEM %"));
    }

    #[test]
    fn slot3_falls_back_to_full_width_below_min_width_and_supports_single_mode() {
        let mut gen = Ring::new(16);
        let mut prompt = Ring::new(16);
        let mut kv = Ring::new(16);
        let mut apu = Ring::new(16);
        let mut apu_mem = Ring::new(16);
        for _ in 0..8 {
            gen.push(50.0);
            prompt.push(100.0);
            kv.push(30.0);
            apu.push(75.0);
            apu_mem.push(40.0);
        }
        let theme = Theme::console();
        let toks = metrics_strip();
        let (stext, _) = strip_layout(&toks);

        // Narrow terminal: width=24 -> body width=22 < GPU_SPLIT_MIN_W (23) -> falls back cleanly
        let narrow = Rect::new(0, 0, 24, 20);
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let wdg_narrow = DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
            seam: None,
            hotkeys: &stext,
            hotkey_toks: &toks,
            show_lanes: false,
            opts: GraphOpts { chars: Chars::Braille(None), colors: Mode::Gradient, ramp: Ramp::Heat, squish: false },
            tick: 1,
            tick_ms: 2000,
            gen: &gen,
            gen_leaky: &mut gl,
            gen_legend: Legend { title: "GEN t/s", parts: vec![] },
            prompt: &prompt,
            prompt_leaky: &mut pl,
            prompt_legend: Legend { title: "PROMPT t/s", parts: vec![] },
            kv: &kv,
            kv_legend: Legend { title: "KV≈ %", parts: vec![] },
            kv_multi: None,
            apu: &apu,
            apu_legend: Legend { title: "GPU %", parts: vec![] },
            apu_mem: Some((&apu_mem, Legend { title: "MEM %", parts: vec![] })),
            rows: Vec::new(),
            hw_strip: None,
            journal_dim: false,
            vis: [true; 4],
            sizes: [PaneSize::Full; 4],
            graph_scroll: 0,
            journal: None,
            journal_h: 0,
            scale: ScalePos::Right,
        };
        let mut buf_narrow = Buffer::empty(narrow);
        wdg_narrow.render_themed(narrow, &mut buf_narrow, &theme);
        let all_narrow: String = (0..narrow.height).map(|y| row_text(&buf_narrow, y, 0, narrow.width)).collect::<Vec<_>>().join("\n");
        assert!(all_narrow.contains("GPU %"));
        assert!(!all_narrow.contains("MEM %"));

        // Single mode (1-row sparklines) renders both GPU % and MEM % side by side
        let wide = Rect::new(0, 0, 80, 20);
        let mut gl2 = LeakyMax::new(0.997);
        let mut pl2 = LeakyMax::new(0.997);
        let wdg_single = DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
            seam: None,
            hotkeys: &stext,
            hotkey_toks: &toks,
            show_lanes: false,
            opts: GraphOpts { chars: Chars::Braille(None), colors: Mode::Gradient, ramp: Ramp::Heat, squish: false },
            tick: 1,
            tick_ms: 2000,
            gen: &gen,
            gen_leaky: &mut gl2,
            gen_legend: Legend { title: "GEN t/s", parts: vec![] },
            prompt: &prompt,
            prompt_leaky: &mut pl2,
            prompt_legend: Legend { title: "PROMPT t/s", parts: vec![] },
            kv: &kv,
            kv_legend: Legend { title: "KV≈ %", parts: vec![] },
            kv_multi: None,
            apu: &apu,
            apu_legend: Legend { title: "GPU %", parts: vec![] },
            apu_mem: Some((&apu_mem, Legend { title: "MEM %", parts: vec![] })),
            rows: Vec::new(),
            hw_strip: None,
            journal_dim: false,
            vis: [true; 4],
            sizes: [PaneSize::Full, PaneSize::Full, PaneSize::Full, PaneSize::Single],
            graph_scroll: 0,
            journal: None,
            journal_h: 0,
            scale: ScalePos::Right,
        };
        let mut buf_single = Buffer::empty(wide);
        wdg_single.render_themed(wide, &mut buf_single, &theme);
        let single_y = (0..wide.height)
            .find(|&y| row_text(&buf_single, y, 0, wide.width).contains("MEM %"))
            .expect("Single-mode slot 3 must show MEM % on the same row");
        let single_row = row_text(&buf_single, single_y, 0, wide.width);
        assert!(single_row.contains("GPU %"), "Single-mode slot 3 missing GPU %: {single_row:?}");
        assert_eq!(buf_single[(40, single_y)].symbol(), " ");
    }
}

#[cfg(test)]
mod c2_layout_tests {
    //! C2 (id:9893f8): top LANES table + the device row (maintainer 2026-12-15:
    //! fixed BELOW the graphs window, density-inverted), thermal ramp,
    //! parity legend cells and the remote-LAN alignment law.
    use super::*;
    use crate::paint::glyphs::Chars;
    use crate::paint::modes::Mode;
    use crate::paint::ramps::Ramp;

    fn strip_fixture() -> HwStrip {
        HwStrip {
            device: "RTX 4060".into(),
            pstate: Some("P0".into()),
            vram: Some((5.2, 8.0)),
            ram: Some((9.4, 15.6)),
            temp_c: Some(70.0),
            power_w: Some(78.0),
            power_estimated: true,
            power_cap_w: Some(120.0),
            fan_pct: Some(30.0),
            throttle: Some(true),
            dense: true,
            clk: Some((2400.0, Some(2700.0))),
            apu_pct: Some(42.0),
            apu_label: "GPU",
            dram_gbs: Some(64.3),
            remote: false,
            moe: None,
            vram_growth_gib_hr: None,
            gguf_est: None,
        }
    }

    fn row_text(buf: &Buffer, y: u16, w: u16) -> String {
        (0..w).map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' ')).collect()
    }

    fn base_widget<'a>(
        gen: &'a Ring,
        gl: &'a mut LeakyMax,
        pl: &'a mut LeakyMax,
        toks: &'a [StripTok],
        stext: &'a str,
    ) -> DashboardWidget<'a> {
        // KV/GPU share GEN's ring data; legends are labels, not truth here.
        let mut kv = Ring::new(8);
        let mut apu = Ring::new(8);
        for _ in 0..8 {
            kv.push(20.0);
            apu.push(50.0);
        }
        // leak 'static by box-leak once per test process: fine for tests.
        let kv: &'static Ring = Box::leak(Box::new(kv));
        let apu: &'static Ring = Box::leak(Box::new(apu));
        let lg = |title: &'static str| Legend { title, parts: vec![] };
        DashboardWidget {
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
            seam: None,
            hotkeys: stext,
            hotkey_toks: toks,
            opts: GraphOpts {
                squish: false,
                chars: Chars::Braille(None),
                colors: Mode::Gradient,
                ramp: Ramp::Heat,
            },
            tick: 1,
            tick_ms: 2000,
            gen,
            gen_leaky: gl,
            gen_legend: lg("GEN t/s"),
            prompt: gen,
            prompt_leaky: pl,
            prompt_legend: lg("PROMPT t/s"),
            kv,
            kv_legend: lg("KV\u{2248} %"),
            kv_multi: None,
            apu,
            apu_legend: lg("GPU %"),
            apu_mem: None,
            hw_strip: Some(strip_fixture()),
            journal_dim: false,
            vis: [true; 4],
            sizes: [PaneSize::Full; 4],
            graph_scroll: 0,
            show_lanes: true,
            journal: None,
            journal_h: 0,
            rows: vec![DashRow {
                cells: ["m", "0", "\u{2014}", "", "\u{2014}", "0.0", "0%", "8k", "\u{2014}"]
                    .map(String::from),
            }],
            scale: ScalePos::Right,
        }
    }

    fn filled_ring() -> &'static Ring {
        let mut r = Ring::new(64);
        for i in 0..64 {
            r.push((i % 9) as f64);
        }
        Box::leak(Box::new(r))
    }

    #[test]
    fn hw_strip_segments_order_and_omissions() {
        let t = Theme::console();
        let segs: Vec<String> = hw_strip_segments(&strip_fixture(), &t)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(
            segs,
            vec![
                "RTX 4060",
                "P0",
                "VRAM 5.2/8.0GiB",
                "70\u{b0}C",
                "~78W/120W",
                "clk 2400/2700MHz",
                "GPU 42%",
                "DRAM 64.3GB/s",
                "Fan 30%",
                "\u{25b2}THROTTLE",
            ],
            "{segs:?}"
        );
        // estimated power wears the tilde; measured does not
        let mut s = strip_fixture();
        s.power_estimated = false;
        assert_eq!(hw_strip_segments(&s, &t)[4].0, "78W/120W");
        // fan absent -> omitted; throttle None/Some(false) -> no badge
        s.fan_pct = None;
        s.throttle = None;
        let segs: Vec<String> =
            hw_strip_segments(&s, &t).into_iter().map(|(x, _)| x).collect();
        assert!(!segs.iter().any(|x| x.contains("Fan") || x.contains("THROTTLE")), "{segs:?}");
        // no dedicated VRAM -> the unified pool rides as UMA
        s.vram = None;
        let segs: Vec<String> =
            hw_strip_segments(&s, &t).into_iter().map(|(x, _)| x).collect();
        assert!(segs[2].starts_with("UMA "), "{segs:?}");
    }
    #[test]
    fn dense_row_folds_the_sheet_minimal_row_keeps_only_the_device() {
        let t = Theme::console();
        // graph ON (dense=false): device name only — the legend owns the
        // data points (maintainer 2026-12-15 density inversion).
        let mut s = strip_fixture();
        s.dense = false;
        let segs: Vec<String> =
            hw_strip_segments(&s, &t).into_iter().map(|(x, _)| x).collect();
        assert_eq!(segs, vec!["RTX 4060"], "minimal row must carry the device only: {segs:?}");
        // graph OFF (dense=true): the folded sheet — power included, so it
        // lives in exactly one place (legend OR row, never both).
        let segs: Vec<String> =
            hw_strip_segments(&strip_fixture(), &t).into_iter().map(|(x, _)| x).collect();
        for want in [
            "P0", "VRAM 5.2/8.0GiB", "70\u{b0}C", "~78W/120W",
            "clk 2400/2700MHz", "GPU 42%", "DRAM 64.3GB/s", "Fan 30%",
            "\u{25b2}THROTTLE",
        ] {
            assert!(segs.contains(&want.to_string()), "dense row lost {want}: {segs:?}");
        }
    }

    #[test]
    fn fmt_clk_collapses_equal_and_missing_max() {
        assert_eq!(fmt_clk(1100.0, Some(2900.0)), "1100/2900MHz");
        assert_eq!(fmt_clk(1600.0, Some(1600.0)), "1600MHz");
        assert_eq!(fmt_clk(800.0, None), "800MHz");
    }

    #[test]
    fn heat4_ramp_green_yellow_orange_red() {
        let t = Theme::console(); // ok=Green warn=Yellow err=Red (named)
        let rgb = |c: Color| match c {
            Color::Rgb(r, g, b) => Some((r, g, b)),
            _ => None,
        };
        // named anchors map onto the xterm triples
        assert_eq!(rgb(heat4(0.0, &t)), Some((0, 204, 0))); // ok
        assert_eq!(rgb(heat4(0.4, &t)), Some((204, 204, 0))); // warn
        assert_eq!(rgb(heat4(1.0, &t)), Some((204, 0, 0))); // err
        // mid warn->err is ORANGE: green channel strictly between
        let mid = rgb(heat4(0.7, &t)).unwrap();
        assert!(mid.0 > 150 && mid.1 > 20 && mid.1 < 160 && mid.2 < 20, "{mid:?}");
        // monotone cooling on the hot half + clamping both ends
        let g = |f| rgb(heat4(f, &t)).unwrap().1;
        for f in [0.4, 0.55, 0.7, 0.85, 1.0] {
            assert!(g(f) <= g(f - 0.15) + 1, "green channel not monotone at {f}");
        }
        assert_eq!(heat4(-3.0, &t), heat4(0.0, &t));
        assert_eq!(heat4(9.0, &t), heat4(1.0, &t));
        // NaN is clamped home, never paints garbage
        assert_eq!(heat4(f64::NAN, &t), heat4(0.0, &t));
    }

    #[test]
    fn temp_frac_floor_and_ceiling() {
        assert_eq!(temp_frac(30.0), 0.0);
        assert_eq!(temp_frac(67.5), 0.5);
        assert_eq!(temp_frac(140.0), 1.0);
    }

    #[test]
    fn lanes_table_on_top_device_row_below_graphs_above_journal() {
        let gen = filled_ring();
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let toks = metrics_strip();
        let stext = strip_text(&toks);
        let area = Rect::new(0, 0, 90, 30);
        let theme = Theme::console();
        // (a) graph ON — maintainer 2026-12-15: the device row keeps the device
        //     name only (the legend owns the data points) and sits BELOW
        //     every graph legend, above the journal/footer.
        let mut w = base_widget(gen, &mut gl, &mut pl, &toks, &stext);
        w.hw_strip = Some({ let mut s = strip_fixture(); s.dense = false; s });
        let mut buf = Buffer::empty(area);
        w.render_themed(area, &mut buf, &theme);
        let rows: Vec<String> = (0..area.height).map(|y| row_text(&buf, y, area.width)).collect();
        let find = |needle: &str| rows.iter().position(|r| r.contains(needle));
        assert!(
            rows[0].contains('\u{250c}') || rows[0].contains('\u{256d}'),
            "table border lost the top: {rows:?}"
        );
        let lanes_y = find("LANES").expect("table header");
        let gen_y = find("GEN t/s").expect("GEN legend");
        let kv_y = find("KV\u{2248} %").expect("KV legend");
        let gpu_y = find("GPU %").expect("GPU legend");
        assert!(lanes_y < gen_y, "LANES table must sit above the graphs");
        assert!(kv_y < gpu_y, "GPU graph must sit below KV");
        let strip_y = find("RTX 4060").expect("device row");
        assert!(gpu_y < strip_y, "device row must sit below the graphs: {gpu_y} >= {strip_y}");
        let srow = &rows[strip_y];
        assert!(srow.contains("RTX 4060"), "device row: {srow:?}");
        for needle in ["VRAM", "P0", "70\u{b0}C", "Fan"] {
            assert!(!srow.contains(needle), "graph ON keeps the row device-only: {srow:?}");
        }
        // (b) graph OFF — the same row folds the whole sheet, still below
        //     the graph stack and above the footer.
        let gen2 = filled_ring();
        let mut gl2 = LeakyMax::new(0.997);
        let mut pl2 = LeakyMax::new(0.997);
        let mut w2 = base_widget(gen2, &mut gl2, &mut pl2, &toks, &stext);
        w2.vis[3] = false;
        let mut buf2 = Buffer::empty(area);
        w2.render_themed(area, &mut buf2, &theme);
        let rows2: Vec<String> = (0..area.height).map(|y| row_text(&buf2, y, area.width)).collect();
        let find2 = |needle: &str| rows2.iter().position(|r| r.contains(needle));
        assert!(find2("GPU %").is_none(), "GPU pane must hide with the toggle");
        let strip_y2 = find2("RTX 4060").expect("device row");
        let kv_y2 = find2("KV\u{2248} %").expect("KV legend");
        assert!(kv_y2 < strip_y2, "device row must sit below the graphs: {kv_y2} >= {strip_y2}");
        let srow2 = &rows2[strip_y2];
        // 90 cols cannot hold the whole fold; the renderer truncates the
        // sheet tail-first (DRAM/fan/throttle last), so the priority head
        // must survive intact at cramped widths.
        for needle in [
            "P0", "VRAM 5.2/8.0GiB", "70\u{b0}C", "~78W/120W",
            "clk 2400/2700MHz", "GPU 42%",
        ] {
            assert!(srow2.contains(needle), "dense row lost {needle}: {srow2:?}");
        }
        // wide render: the full folded sheet fits
        let gen3 = filled_ring();
        let mut gl3 = LeakyMax::new(0.997);
        let mut pl3 = LeakyMax::new(0.997);
        let mut w3 = base_widget(gen3, &mut gl3, &mut pl3, &toks, &stext);
        w3.vis[3] = false;
        let area_wide = Rect::new(0, 0, 160, 30);
        let mut buf3 = Buffer::empty(area_wide);
        w3.render_themed(area_wide, &mut buf3, &theme);
        let wide_row = (0..area_wide.height)
            .map(|y| row_text(&buf3, y, area_wide.width))
            .find(|r| r.contains("RTX 4060"))
            .expect("device row at wide width");
        for needle in ["DRAM 64.3GB/s", "Fan 30%", "\u{25b2}THROTTLE"] {
            assert!(wide_row.contains(needle), "wide dense row lost {needle}: {wide_row:?}");
        }
        // footer rides the last row in both renders
        let footer = rows[area.height as usize - 1].clone();
        assert!(footer.contains("Journal") && footer.contains("Quit"));
        let footer2 = rows2[area.height as usize - 1].clone();
        assert!(footer2.contains("Journal") && footer2.contains("Quit"));
    }

    #[test]
    fn remote_layout_hides_strip_gpu_and_dims_journal() {
        let gen = filled_ring();
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let toks = metrics_strip();
        let stext = strip_text(&toks);
        let area = Rect::new(0, 0, 90, 30);
        let mut buf = Buffer::empty(area);
        let theme = Theme::console();
        let mut w = base_widget(gen, &mut gl, &mut pl, &toks, &stext);
        // the remote law: no strip, GPU pane hidden, journal hint dimmed
        w.hw_strip = None;
        w.vis = [true, true, true, false];
        w.journal_dim = true;
        w.render_themed(area, &mut buf, &theme);
        let all: String =
            (0..area.height).map(|y| row_text(&buf, y, area.width)).collect::<Vec<_>>().join("\n");
        assert!(!all.contains("RTX 4060"), "local device leaked into a remote layout");
        assert!(!all.contains("VRAM"), "local VRAM leaked into a remote layout");
        assert!(!all.contains("GPU %"), "local GPU pane leaked into a remote layout");
        // the LANES table keeps its top seat (no stale geometry)
        let top = row_text(&buf, 0, area.width);
        assert!(top.contains('\u{250c}') || top.contains('\u{256d}'), "{top:?}");
        // Journal word: fully dim — NO accent on the hot letter
        let strip_y = area.height - 1;
        assert_eq!(buf[(1, strip_y)].fg, theme.dim, "Journal hot letter must stay dim");
    }

    #[test]
    fn hw_strip_moe_badge_and_remote_tag() {
        let theme = Theme::console();
        // Dense model (moe = None): no EXP badge.
        let dense = HwStrip {
            device: "GPU".into(),
            dense: true,
            remote: false,
            moe: None,
            ..Default::default()
        };
        let dense_txt: String = hw_strip_segments(&dense, &theme)
            .into_iter()
            .map(|(t, _)| t)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!dense_txt.contains("EXP"), "{dense_txt:?}");
        assert!(!dense_txt.contains("(remote)"), "{dense_txt:?}");

        // MoE remote model with degraded residency: both EXP badge (warn) and (remote) tag.
        let moe = HwStrip {
            device: "GPU".into(),
            dense: true,
            remote: true,
            moe: Some((78.0, true)),
            ..Default::default()
        };
        let segs = hw_strip_segments(&moe, &theme);
        let moe_txt: String = segs.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join(" ");
        assert!(moe_txt.contains("EXP 78% vram"), "{moe_txt:?}");
        assert!(moe_txt.contains("(remote)"), "{moe_txt:?}");
        let exp_seg = segs.iter().find(|(t, _)| t.contains("EXP")).unwrap();
        assert_eq!(exp_seg.1.fg, Some(theme.warn));
    }

    #[test]
    fn local_journal_word_keeps_its_accent() {
        let gen = filled_ring();
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let toks = metrics_strip();
        let stext = strip_text(&toks);
        let area = Rect::new(0, 0, 90, 30);
        let mut buf = Buffer::empty(area);
        let theme = Theme::console();
        base_widget(gen, &mut gl, &mut pl, &toks, &stext).render_themed(area, &mut buf, &theme);
        let strip_y = area.height - 1;
        assert_eq!(buf[(1, strip_y)].fg, theme.accent, "local Journal keeps the accent");
    }

    #[test]
    fn narrow_terminal_truncates_the_strip_without_panicking() {
        let gen = filled_ring();
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let toks = metrics_strip();
        let stext = strip_text(&toks);
        let theme = Theme::console();
        for w in [1u16, 5, 9, 13, 24, 40] {
            let area = Rect::new(0, 0, w, 1);
            let mut buf = Buffer::empty(area);
            draw_hw_strip(&mut buf, area, &strip_fixture(), &theme);
            // never panics at any width; content simply clips at the edge
        }
        // even the full-widget at a tiny width renders (table may collapse,
        // the device row rides a fixed line below the graphs window)
        let area = Rect::new(0, 0, 24, 20);
        let mut buf = Buffer::empty(area);
        base_widget(gen, &mut gl, &mut pl, &toks, &stext).render_themed(area, &mut buf, &theme);
    }

    #[test]
    fn strip_row_is_charged_once_across_the_budget() {
        // maintainer 2026-12-15: the device row is a fixed row BELOW the window —
        // dash_avail_h charges its row exactly once, and graph_heights gets
        // the window's full height (never double-charging the panes).
        assert_eq!(dash_avail_h(30, 10, 1), 18); // chrome + pane + strip
        assert_eq!(dash_avail_h(30, 10, 0), 19);
        assert_eq!(dash_avail_h(30, 0, 1), 28);
        let all = [true; 4];
        let full = [PaneSize::Full; 4];
        for win in 4..40u16 {
            let h = graph_heights(win, &all, &full, &GraphKind::DEFAULT_ORDER);
            assert_eq!(h.iter().sum::<u16>(), win);
        }
        // hw_strip_h is exactly one row / nothing
        assert_eq!(hw_strip_h(true), 1);
        assert_eq!(hw_strip_h(false), 0);
        // the C2 chrome is only the hotkey strip
        assert_eq!(CHROME_H, 1);
        // graphs_rect: the graphs start BELOW the table now
        let body = Rect::new(1, 1, 78, 30);
        assert_eq!(graphs_rect(body, 6, 12).y, body.y + 6);
    }

    #[test]
    fn raw_heat_legend_part_paints_the_ramp() {
        let t = Theme::console();
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 3));
        let lg = Legend {
            title: "GPU %",
            parts: vec![
                Part::RawHeat("clk", "1100/2900MHz".into(), 1.0),
                Part::RawHeat("pwr", "~78W/120W".into(), 0.0),
            ],
        };
        let used = draw_legend(&mut buf, Rect::new(0, 0, 60, 1), &lg, &t);
        assert!(used > 0);
        // full clock ratio lands on the ramp's err anchor; idle power on ok
        let text = row_text(&buf, 0, 60);
        let clk_x = text.find("1100/2900MHz").unwrap() as u16;
        let pwr_x = text.find("~78W/120W").unwrap() as u16;
        assert_eq!(buf[(clk_x, 0)].fg, heat4(1.0, &t));
        assert_eq!(buf[(pwr_x, 0)].fg, heat4(0.0, &t));
        // Raw stays plain bright (no ramp) — parity with the old parts
        let mut buf2 = Buffer::empty(Rect::new(0, 0, 60, 3));
        draw_legend(
            &mut buf2,
            Rect::new(0, 0, 60, 1),
            &Legend { title: "MEM %", parts: vec![Part::Raw("dram", "64.3GB/s".into())] },
            &t,
        );
        let text2 = row_text(&buf2, 0, 60);
        let x = text2.find("64.3GB/s").unwrap() as u16;
        assert_eq!(buf2[(x, 0)].fg, t.fg_bright);
    }
    #[test]
    fn single_row_spark_survives_a_long_legend_tail_trim() {
        // maintainer 2026-12-15: in a single-size GPU/MEM row the micro graph
        // feeds first — a long GPU% legend trims tail-first, both halves
        // keep a braille spark.
        let mut gen = Ring::new(32);
        let mut prompt = Ring::new(32);
        let mut kv = Ring::new(32);
        let mut apu = Ring::new(32);
        let mut apu_mem = Ring::new(32);
        for _ in 0..12 {
            gen.push(55.0);
            prompt.push(420.0);
            kv.push(45.0);
            apu.push(80.0);
            apu_mem.push(64.0);
        }
        let area = Rect::new(0, 0, 120, 30);
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);
        let toks = metrics_strip();
        let (stext, _) = strip_layout(&toks);
        let theme = Theme::console();
        let wdg = DashboardWidget {
            seam: None,
            hotkeys: &stext,
            hotkey_toks: &toks,
            show_lanes: false,
            opts: GraphOpts {
                chars: Chars::Braille(None),
                colors: Mode::Gradient,
                ramp: Ramp::Heat,
                squish: false,
            },
            tick: 4,
            tick_ms: 2000,
            gen: &gen,
            gen_leaky: &mut gl,
            gen_legend: Legend { title: "GEN t/s", parts: vec![] },
            prompt: &prompt,
            prompt_leaky: &mut pl,
            prompt_legend: Legend { title: "PROMPT t/s", parts: vec![] },
            kv: &kv,
            kv_legend: Legend { title: "KV\u{2248} %", parts: vec![] },
            kv_multi: None,
            apu: &apu,
            apu_legend: Legend {
                title: "GPU %",
                parts: vec![
                    Part::Raw("clk", "2400MHz".into()),
                    Part::Raw("pwr", "79W".into()),
                    Part::RawHeat("temp", "79\u{b0}C".into(), 0.8),
                    Part::Raw("vram", "0.4/2.0GiB".into()),
                    Part::Raw("pstate", "P0".into()),
                ],
            },
            apu_mem: Some((
                &apu_mem,
                Legend { title: "MEM %", parts: vec![Part::Raw("dram", "163.8GB/s".into())] },
            )),
            rows: Vec::new(),
            hw_strip: None,
            journal_dim: false,
            vis: [true; 4],
            sizes: [PaneSize::Full, PaneSize::Full, PaneSize::Full, PaneSize::Single],
            graph_scroll: 0,
            journal: None,
            journal_h: 0,
            scale: ScalePos::Right,
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
        };
        let mut buf = Buffer::empty(area);
        buf.set_style(area, Style::default().fg(theme.fg).bg(theme.bg));
        wdg.render_themed(area, &mut buf, &theme);
        let y = (0..area.height)
            .find(|&y| row_text(&buf, y, area.width).contains("GPU %"))
            .expect("single GPU/MEM row must render");
        let row = row_text(&buf, y, area.width);
        assert!(row.contains("MEM %"), "MEM half must stay on the row: {row:?}");
        // both halves carry braille spark glyphs (split at half width)
        let half = (area.width / 2) as usize;
        let braille = |x0: usize, x1: usize| -> usize {
            (x0..x1.min(area.width as usize))
                .filter(|&x| {
                    buf[(x as u16, y)]
                        .symbol()
                        .chars()
                        .next()
                        .map(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
                        .unwrap_or(false)
                })
                .count()
        };
        assert!(braille(1, half) >= 4, "left (GPU) spark starved: {row:?}");
        assert!(braille(half + 1, area.width as usize) >= 4, "right (MEM) spark starved: {row:?}");
        // and the trimmed legend dropped the tail before the spark floor
        assert!(!row.contains("pstate"), "tail parts must trim at 120 cols: {row:?}");
    }
    #[test]
    fn sections_rects_default_matches_classic_and_reorders() {
        let body = Rect::new(1, 0, 100, 30);
        let (l, g, j) = sections_rects(body, 6, 12, 1, 4, &Section::DEFAULT_ORDER);
        assert_eq!(l.unwrap().y, 0);
        assert_eq!(g.y, 6);
        // journal sits below graphs + glued strip row = where the classic
        // bottom anchor landed (table+graph fills avail exactly)
        assert_eq!(j.unwrap().y, 19);
        let (l2, g2, j2) =
            sections_rects(body, 6, 12, 1, 4, &[Section::Graphs, Section::Journal, Section::Lanes]);
        assert_eq!(g2.y, 0);
        assert_eq!(j2.unwrap().y, 13);
        assert_eq!(l2.unwrap().y, 17);
        let (l3, _, j3) = sections_rects(body, 0, 12, 0, 0, &Section::DEFAULT_ORDER);
        assert!(l3.is_none() && j3.is_none(), "hidden sections claim nothing");
    }
    #[test]
    fn graph_heights_follow_the_configured_stack_order() {
        use super::PaneSize::{Full, Single};
        use GraphKind::*;
        let all = [true; 4];
        let h = graph_heights(20, &all, &[Full; 4], &[Kv, Gen, Prompt, Gpu]);
        assert_eq!(h.len(), 4);
        assert_eq!(h.iter().sum::<u16>(), 20);
        // a single pane keeps its one row wherever the list parks it
        let h2 = graph_heights(14, &all, &[Single, Full, Full, Full], &[Gpu, Gen, Prompt, Kv]);
        assert_eq!(h2[1], 1, "single (GEN) at stack slot 1 keeps its row");
        assert!(h2[0] >= 3 && h2[2] >= 3 && h2[3] >= 3);
        assert_eq!(h2.iter().sum::<u16>(), 14);
    }
}

#[cfg(test)]
mod kv_dual_mode_render_tests {
    use super::*;

    fn row_str(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf.cell((x, y)).unwrap().symbol().chars().next().unwrap_or(' '))
            .collect()
    }

    #[test]
    fn kv_split_and_stacked_render_and_narrow_fallback() {
        let theme = Theme::console();
        let mut s0 = Ring::new(60);
        let mut s1 = Ring::new(60);
        let mut sh0 = Ring::new(60);
        let mut sh1 = Ring::new(60);
        for _ in 0..20 {
            s0.push(100.0);
            s1.push(0.0);
            sh0.push(40.0);
            sh1.push(30.0);
        }
        let gen = Ring::new(60);
        let prompt = Ring::new(60);
        let mut kv = Ring::new(60);
        kv.push(70.0);
        let apu = Ring::new(60);
        let mut gl = LeakyMax::new(0.997);
        let mut pl = LeakyMax::new(0.997);

        let slot_rings = vec![s0, s1];
        let share_rings = vec![sh0, sh1];

        // Split mode: side-by-side S0 and S1 labels
        let area = Rect::new(0, 0, 80, 14);
        let mut buf = Buffer::empty(area);
        let w = DashboardWidget {
            hotkeys: "",
            hotkey_toks: &[],
            opts: GraphOpts {
                squish: false,
                chars: crate::paint::glyphs::Chars::Braille(None),
                colors: crate::paint::modes::Mode::Gradient,
                ramp: crate::paint::ramps::Ramp::from_name("heat"),
            },
            tick: 1,
            tick_ms: 2000,
            gen: &gen,
            gen_leaky: &mut gl,
            gen_legend: Legend { title: "GEN t/s", parts: vec![] },
            seam: None,
            prompt: &prompt,
            prompt_leaky: &mut pl,
            prompt_legend: Legend { title: "PROMPT t/s", parts: vec![] },
            kv: &kv,
            kv_legend: Legend { title: "KV≈ %", parts: vec![] },
            kv_multi: Some(KvMulti {
                mode: KvMode::Split,
                slot_rings: &slot_rings,
                share_rings: &share_rings,
                static_split: true,
            }),
            apu: &apu,
            apu_legend: Legend { title: "GPU %", parts: vec![] },
            apu_mem: None,
            hw_strip: None,
            journal_dim: false,
            vis: [false, false, true, false],
            sizes: [PaneSize::Full; 4],
            graph_scroll: 0,
            show_lanes: false,
            journal: None,
            journal_h: 0,
            rows: vec![],
            scale: ScalePos::Right,
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
        };
        w.render_themed(area, &mut buf, &theme);
        let top = row_str(&buf, 0);
        assert!(top.contains("KV S0") && top.contains("KV S1"), "split legend missing: {top:?}");

        // Stacked mode: distinct fg colors for S0 (theme.ok) and S1 (theme.accent)
        let mut sbuf = Buffer::empty(Rect::new(0, 0, 60, 10));
        draw_kv_stacked(
            &mut sbuf,
            Rect::new(0, 0, 60, 10),
            &share_rings,
            ScalePos::Right,
            false,
            &theme,
        );
        let s_top = row_str(&sbuf, 0);
        assert!(s_top.contains("KV 70.0%") && s_top.contains("S0 40.0%") && s_top.contains("S1 30.0%"), "{s_top:?}");
        let mut saw_s0 = false;
        let mut saw_s1 = false;
        for y in 1..10u16 {
            for x in 0..60u16 {
                let c = sbuf.cell((x, y)).unwrap();
                if c.symbol() == "\u{2588}" {
                    if c.fg == theme.ok {
                        saw_s0 = true;
                    }
                    if c.fg == theme.accent {
                        saw_s1 = true;
                    }
                }
            }
        }
        assert!(saw_s0 && saw_s1, "expected both S0 (ok) and S1 (accent) stacked bars");

        // Narrow terminal safety (width=40, height=1/6)
        for &(nw, nh) in &[(40u16, 6u16), (40, 1), (60, 4)] {
            let mut nbuf = Buffer::empty(Rect::new(0, 0, nw, nh));
            draw_kv_stacked(
                &mut nbuf,
                Rect::new(0, 0, nw, nh),
                &share_rings,
                ScalePos::Right,
                nh == 1,
                &theme,
            );
        }
    }
}
