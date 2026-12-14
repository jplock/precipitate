//! The Sizing tab.

use super::{accent, dim, panel, stat_card};
use crate::{App, logo};
use precip_engine::sizing::{Bound, Fit, Outcome};
use ratatui::prelude::*;
use ratatui::widgets::{Padding, Paragraph, Row, Table};

pub(crate) fn draw_sizing(app: &App, frame: &mut Frame, area: Rect) {
    let Some(v) = &app.sizing else {
        frame.render_widget(
            Paragraph::new("  Sizing appears once a scan has been stored.")
                .style(dim())
                .block(panel("Sizing")),
            area,
        );
        return;
    };
    let r = &v.result;
    let a = v.assumptions;
    let cap = r.sled_capacity;
    let [cards, assumptions, body] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(5),
        Constraint::Min(6),
    ])
    .areas(area);
    let card_areas =
        Layout::horizontal([Constraint::Ratio(1, 5); 5]).split(cards);
    // A count that leaves out instances that can move is a lower bound.
    let at_least = if r.is_complete() { "" } else { "at least " };
    let cards = [
        (
            "Racks",
            format!("{at_least}{}", r.racks),
            format!("{} sleds, {} empty positions", r.sleds, r.empty_slots),
        ),
        (
            "Sleds",
            format!(
                "{at_least}{} = {} + {} spare",
                r.sleds, r.demand_sleds, r.headroom_sleds
            ),
            match r.bound {
                Bound::Compute => format!(
                    "set by compute ({}; storage {})",
                    r.compute_sleds, r.storage_sleds
                ),
                Bound::Storage => format!(
                    "set by storage ({}; compute {})",
                    r.storage_sleds, r.compute_sleds
                ),
            },
        ),
        (
            "Per sled usable",
            format!("{:.0} vCPU", cap.vcpus),
            format!(
                "{:.0} GiB, {:.1} TiB at {:.0}%",
                cap.memory_gib,
                cap.disk_tib,
                a.threshold * 100.0
            ),
        ),
        (
            "Growth",
            format!("x{:.1}", a.growth_factor),
            if a.growth_factor == 1.0 {
                "the estate as scanned, no growth".to_string()
            } else {
                "on vCPU, memory and disk".to_string()
            },
        ),
        (
            "Profile",
            v.profile.name.clone(),
            format!(
                "release {}, {} sleds/rack",
                v.profile.oxide_release, v.profile.sleds_per_rack
            ),
        ),
    ];
    for (i, (title, value, note)) in cards.into_iter().enumerate() {
        frame.render_widget(stat_card(title, value, &note), card_areas[i]);
    }

    // What each key changes, with the current value and its effect.
    let key = |k: &str| {
        Span::styled(format!(" {k} "), accent().add_modifier(Modifier::BOLD))
    };
    let setting = |v: String| {
        Span::styled(
            format!("{v:<10}"),
            Style::default().add_modifier(Modifier::BOLD),
        )
    };
    let lines = vec![
        Line::from(vec![
            key("g/G"),
            Span::raw(" growth     "),
            setting(format!("x{:.1}", a.growth_factor)),
            Span::styled(
                "multiplies every instance's vCPU, memory and disk before packing; x1.3 sizes for 30% more than today",
                dim(),
            ),
        ]),
        Line::from(vec![
            key(" t "),
            Span::raw(" threshold  "),
            setting(format!("{:.0}%", a.threshold * 100.0)),
            Span::styled(
                format!(
                    "share of each sled the packer may fill; the rest ({:.0}%) stays free for placement, maintenance and growth (RFD 70 default 75%)",
                    (1.0 - a.threshold) * 100.0
                ),
                dim(),
            ),
        ]),
        Line::from(vec![
            key(" n "),
            Span::raw(" headroom   "),
            setting(format!("N+{}", a.headroom)),
            Span::styled(
                format!(
                    "spare sleds in every rack, on top of demand, so {} can fail or be serviced without crossing the threshold",
                    match a.headroom {
                        0 => "none".to_string(),
                        1 => "one sled".to_string(),
                        n => format!("{n} sleds"),
                    }
                ),
                dim(),
            ),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel("Assumptions").padding(Padding::horizontal(1))),
        assumptions,
    );

    let [table_area, findings_area] = Layout::vertical([
        Constraint::Percentage(50),
        Constraint::Percentage(50),
    ])
    .areas(body);
    let widest = v
        .demand
        .iter()
        .map(|d| d.pair.workload.as_str().len())
        .max()
        .unwrap_or(8)
        .clamp(8, 48);
    let rows: Vec<Row> = v
        .demand
        .iter()
        .map(|d| {
            Row::new(vec![
                d.pair.workload.to_string(),
                d.pair.environment.to_string(),
                d.instances.to_string(),
                d.packed.to_string(),
                d.vcpus.to_string(),
                d.memory_gib.to_string(),
                d.disk_gib.to_string(),
                d.clean.to_string(),
                d.remediate.to_string(),
                d.blocked.to_string(),
            ])
            .style(if d.blocked > 0 {
                Style::default().fg(logo::OX_YELLOW)
            } else {
                Style::default()
            })
        })
        .collect();
    let totals =
        v.demand.iter().fold((0usize, 0usize, 0u64, 0u64, 0u64), |t, d| {
            (
                t.0 + d.instances,
                t.1 + d.packed,
                t.2 + d.vcpus,
                t.3 + d.memory_gib,
                t.4 + d.disk_gib,
            )
        });
    let title = format!(
        "Packed onto sleds, before growth   {} of {} instances, {} vCPU, {} GiB memory, {} GiB disk   (allocated, one to one)",
        totals.1, totals.0, totals.2, totals.3, totals.4
    );
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Length(u16::try_from(widest).unwrap_or(48)),
                Constraint::Length(10),
                Constraint::Length(5),
                Constraint::Length(6),
                Constraint::Length(6),
                Constraint::Length(7),
                Constraint::Length(9),
                Constraint::Length(11),
                Constraint::Length(13),
                Constraint::Length(12),
            ],
        )
        .column_spacing(2)
        .header(
            Row::new([
                "workload",
                "env",
                "inst",
                "packed",
                "vCPU",
                "GiB",
                "disk GiB",
                "fits as-is",
                "needs changes",
                "cannot move",
            ])
            .style(dim()),
        )
        .block(panel(&title).padding(Padding::horizontal(1))),
        table_area,
    );

    // What is not in the count comes first: it is what the buyer has to
    // add back or accept.
    let outcomes = r.outcomes();
    let warn = Style::default().fg(logo::OX_YELLOW);
    // The totals come first so a long list of instances cannot push them
    // off the panel.
    let mut lines: Vec<Line> = Vec::new();
    for n in &v.inputs.not_sized {
        lines.push(Line::from(vec![
            Span::styled("not sized      ", warn),
            Span::raw(format!("{} ", n.disposition)),
            Span::styled(n.summary(), dim()),
        ]));
    }
    for line in v.inputs.not_counted.lines() {
        lines.push(Line::from(vec![
            Span::styled("never sized    ", warn),
            Span::styled(line, dim()),
        ]));
    }
    let stopped = v
        .inputs
        .instances
        .iter()
        .filter(|i| i.stopped && outcomes.of(&i.arn) == Outcome::Packed)
        .count();
    if stopped > 0 {
        lines.push(Line::from(vec![
            Span::styled("counted        ", accent()),
            Span::styled(
                format!(
                    "{stopped} stopped instances are sized like the running ones"
                ),
                dim(),
            ),
        ]));
    }
    let mut instances: Vec<Line> = Vec::new();
    for i in &v.inputs.instances {
        let (tag, why) = match outcomes.of(&i.arn) {
            Outcome::NoKnownSize => (
                "not counted    ",
                "no vCPU or memory known for the instance type".to_string(),
            ),
            Outcome::TooLarge => (
                "not counted    ",
                format!(
                    "{:.0} vCPU, {:.0} GiB after growth is more than one sled's {:.0} vCPU, {:.0} GiB",
                    f64::from(i.vcpus) * a.growth_factor,
                    i.memory_gib as f64 * a.growth_factor,
                    cap.vcpus,
                    cap.memory_gib
                ),
            ),
            Outcome::CannotMove => ("not counted    ", i.findings_text()),
            Outcome::Packed | Outcome::NotSized => continue,
        };
        instances.push(Line::from(vec![
            Span::styled(tag, warn),
            Span::raw(format!("{} ({}) ", i.name, i.instance_type)),
            Span::styled(why, dim()),
        ]));
    }
    let not_counted = instances.len();
    lines.extend(instances);
    let changes: Vec<Line> = v
        .inputs
        .instances
        .iter()
        .filter(|i| i.fit == Fit::NeedsRemediation)
        .map(|i| {
            Line::from(vec![
                Span::styled("needs changes  ", accent()),
                Span::raw(format!("{} ({}) ", i.name, i.instance_type)),
                Span::styled(i.findings_text(), dim()),
            ])
        })
        .collect();
    let need_changes = changes.len();
    lines.extend(changes);
    frame.render_widget(
        Paragraph::new(lines).block(
            panel(&format!(
                "Not in the count, and findings   {not_counted} instances not counted, {need_changes} need changes before moving"
            ))
            .padding(Padding::horizontal(1)),
        ),
        findings_area,
    );
}
