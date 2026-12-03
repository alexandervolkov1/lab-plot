//! Presentation uses original samples, never interpolated values across gaps.
use crate::{
    plots::{MAIN_PANE, PlotPane, PlotSample, PlotSeries, PlotState},
    tcp_client::{Reading, ScalarValue},
};
use chrono::{DateTime, Local, Utc};
use eframe::egui;
use egui_plot::{
    Corner, GridInput, GridMark, ItemId, ItemIdSet, Legend, Line, Plot, PlotBounds, PlotMemory,
    PlotPoints, PlotTransform, Points,
};
use std::ops::RangeInclusive;

fn local_time(seconds: f64) -> Option<DateTime<Local>> {
    if !(0.0..253402214400.0).contains(&seconds) {
        return None;
    }
    DateTime::<Utc>::from_timestamp_millis((seconds * 1000.0).round() as i64)
        .map(|t| t.with_timezone(&Local))
}

pub fn measurement_time(ms: u64) -> Option<String> {
    // Bound before conversion and local timezone arithmetic (also on Windows).
    if ms >= 253402214400000 {
        return None;
    }
    let time = DateTime::<Utc>::from_timestamp_millis(i64::try_from(ms).ok()?)?;
    Some(
        time.with_timezone(&Local)
            .format("%d.%m.%Y %H:%M:%S%.3f %:z")
            .to_string(),
    )
}

pub fn time_grid_steps(input: GridInput) -> [f64; 3] {
    // egui_plot's default minimum grid spacing is 8 points. Aim for time ticks
    // about 160 points apart, including in narrow windows and while zooming.
    let minimum = (input.base_step_size * (160.0 / 8.0)).max(0.001);
    let step = [
        0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0,
        60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0, 14400.0, 21600.0, 43200.0,
        86400.0,
    ]
    .into_iter()
    .find(|&step| step >= minimum)
    .unwrap_or_else(|| 86400.0 * (minimum / 86400.0).ceil());
    [step, step * 5.0, step * 10.0]
}

pub fn format_x_mark(mark: GridMark, range: &RangeInclusive<f64>, width: f32) -> String {
    let Some(time) = local_time(mark.value) else {
        return String::new();
    };
    let across_days = local_time(*range.start())
        .zip(local_time(*range.end()))
        .is_none_or(|(a, b)| a.date_naive() != b.date_naive());
    let format = if mark.step_size < 1.0 || time.timestamp_subsec_millis() != 0 {
        "%H:%M:%S%.3f"
    } else {
        "%H:%M:%S"
    };
    let mut label = time.format(format).to_string();
    if across_days {
        label = format!("{}\n{label}", time.format("%d.%m.%Y"));
    }
    let longest_line = label.lines().map(str::len).max().unwrap_or(0);
    let margin = (range.end() - range.start()).abs() * (longest_line as f64 * 3.5 + 8.0)
        / f64::from(width.max(1.0));
    if mark.value < range.start() + margin || mark.value > range.end() - margin {
        String::new()
    } else {
        label
    }
}

pub fn scalar_text(value: &ScalarValue) -> String {
    match value {
        ScalarValue::Integer(v) => v.to_string(),
        ScalarValue::Float(v) => v.to_string(),
        ScalarValue::Boolean(v) => v.to_string(),
    }
}

pub fn sample_text(name: &str, unit: &str, sample: &PlotSample) -> Option<String> {
    if !sample.xy.iter().all(|v| v.is_finite()) {
        return None;
    }
    if let Some(m) = &sample.measurement {
        match &m.reading {
            Reading::Value { value, unit } if !matches!(value, ScalarValue::Boolean(_)) => {
                let time = measurement_time(m.completed_at_unix_ms)?;
                Some(format!("{name}\n{time}\n{} {unit}", scalar_text(value)))
            }
            _ => None,
        }
    } else {
        Some(format!(
            "{name}\nx = {}\n{} {unit}",
            sample.xy[0], sample.xy[1]
        ))
    }
}

/// A shared axis is temporal only when all retained points are observations.
/// Manual or mixed plots keep their numeric axis.
pub fn time_axis(plots: &PlotState) -> bool {
    time_bounds(plots.series.iter()).is_some()
}

pub fn nearest_sample<'a>(
    plots: &'a PlotState,
    transform: &PlotTransform,
    pointer: egui::Pos2,
    hidden: &ItemIdSet,
    radius: f32,
) -> Option<(&'a str, &'a str, &'a PlotSample)> {
    nearest_in_series(plots.series.iter(), transform, pointer, hidden, radius)
}

fn nearest_in_series<'a>(
    series: impl Iterator<Item = (&'a String, &'a PlotSeries)>,
    transform: &PlotTransform,
    pointer: egui::Pos2,
    hidden: &ItemIdSet,
    radius: f32,
) -> Option<(&'a str, &'a str, &'a PlotSample)> {
    let mut nearest = None;
    let mut distance = radius * radius;
    for (name, series) in series {
        for range in series.segments() {
            if hidden.contains(&ItemId::new((name, series.sample_unit(range.start)))) {
                continue;
            }
            for index in range {
                let sample = &series.points[index];
                if !sample.xy.iter().all(|v| v.is_finite()) {
                    continue;
                }
                let screen = transform.position_from_point(&sample.xy.into());
                if !transform.frame().contains(screen) {
                    continue;
                }
                let d = screen.distance_sq(pointer);
                if d <= distance && sample_text(name, &series.unit, sample).is_some() {
                    distance = d;
                    nearest = Some((name.as_str(), series.unit.as_str(), sample));
                }
            }
        }
    }
    nearest
}

fn curve_color(series: &PlotSeries) -> egui::Color32 {
    const COLORS: [[u8; 3]; 5] = [
        [115, 208, 255],
        [186, 230, 126],
        [255, 204, 102],
        [212, 191, 255],
        [242, 135, 121],
    ];
    let [r, g, b] = series
        .color()
        .unwrap_or(COLORS[series.color_index % COLORS.len()]);
    egui::Color32::from_rgb(r, g, b)
}

fn pane_series<'a>(
    plots: &'a PlotState,
    pane: &'a PlotPane,
) -> impl Iterator<Item = (&'a String, &'a PlotSeries)> {
    plots.series.iter().filter(|(_, s)| s.pane() == pane.id)
}

/// Empty or mixed panes do not participate in the time group.
fn time_bounds<'a>(
    series: impl Iterator<Item = (&'a String, &'a PlotSeries)>,
) -> Option<PlotBounds> {
    let mut bounds = PlotBounds::NOTHING;
    let mut has_observations = false;
    for (_, series) in series {
        for sample in &series.points {
            sample.measurement.as_ref()?;
            bounds.extend_with_x(sample.xy[0]);
            has_observations = true;
        }
    }
    has_observations.then_some(bounds)
}

fn pane_plot_id(parent: egui::Id, pane: &PlotPane) -> egui::Id {
    if pane.id == MAIN_PANE {
        parent.with("main_plot")
    } else {
        parent.with(("plot_pane", &pane.id))
    }
}

pub fn show_panes(ui: &mut egui::Ui, plots: &PlotState) {
    const MIN_PLOT_HEIGHT: f32 = 220.0;
    let parent = ui.scope_id();
    let panes = plots.panes();
    let expanded: Vec<_> = ui.data_mut(|data| {
        panes
            .iter()
            .map(|pane| {
                let id = pane_plot_id(parent, pane).with("collapsed");
                data.get_temp::<u64>(id) != Some(plots.pane_generation(&pane.id))
            })
            .collect()
    });
    let open_count = expanded.iter().filter(|&&open| open).count();
    let time_ranges: Vec<_> = panes
        .iter()
        .map(|pane| {
            if open_count == 0 {
                None
            } else {
                time_bounds(pane_series(plots, pane))
            }
        })
        .collect();

    // Keep the time link when some of its panes are collapsed. Auto-fit runs
    // per plot, so seed the linked plots with the same range across observations.
    let observations = || time_ranges.iter().flatten();
    let shared_range = (observations().count() > 1).then(|| {
        let mut bounds = PlotBounds::NOTHING;
        for range in observations() {
            bounds.merge_x(range);
        }
        bounds.range_x()
    });

    let gap = ui.spacing().item_spacing.y;
    let header_height =
        ui.spacing().interact_size.y.max(
            ui.text_style_height(&egui::TextStyle::Heading) + 2.0 * ui.spacing().button_padding.y,
        );
    let headers_height = header_height * panes.len() as f32 + gap * (panes.len() - 1) as f32;
    let remaining = ui.available_height() - headers_height;
    let overflow = remaining < (MIN_PLOT_HEIGHT + gap) * open_count as f32;
    let height = (remaining / open_count.max(1) as f32 - gap).max(MIN_PLOT_HEIGHT);
    let stacked = panes.len() > 1;
    let time_group = parent.with("plot_time_axes");
    let draw = |ui: &mut egui::Ui| {
        for ((pane, range), expanded) in panes.iter().zip(time_ranges).zip(expanded) {
            let plot_id = pane_plot_id(parent, pane);
            if pane_header(ui, pane, plot_id.with("header"), expanded, header_height).clicked() {
                ui.data_mut(|data| {
                    let id = plot_id.with("collapsed");
                    if expanded {
                        data.insert_temp(id, plots.pane_generation(&pane.id));
                    } else {
                        data.remove::<u64>(id);
                    }
                });
                // Recompute the distribution for the entire stack on the next frame.
                ui.ctx().request_repaint();
            }
            if expanded {
                let axis = match (range, &shared_range) {
                    (None, _) => XAxis::Numeric,
                    (Some(_), None) => XAxis::Time,
                    (Some(_), Some(shared)) => XAxis::LinkedTime(time_group, shared),
                };
                show_pane(
                    ui,
                    plots,
                    pane,
                    plot_id,
                    axis,
                    height,
                    !stacked && !overflow,
                );
            }
        }
    };
    if overflow {
        egui::ScrollArea::vertical()
            .id_salt(parent.with("plot_scroll"))
            .show(ui, draw);
    } else {
        draw(ui);
    }
}

fn pane_header(
    ui: &mut egui::Ui,
    pane: &PlotPane,
    id: egui::Id,
    expanded: bool,
    height: f32,
) -> egui::Response {
    let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), height));
    let response = ui.interact(rect, id, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::DisclosureTriangle, ui.is_enabled(), &pane.title)
    });
    ui.ctx()
        .accesskit_node_builder(id, |node| node.set_expanded(expanded));
    if ui.is_rect_visible(rect) {
        let visuals = *ui.style().interact(&response);
        if response.hovered() || response.has_focus() {
            ui.painter().rect(
                rect,
                visuals.corner_radius,
                visuals.weak_bg_fill,
                visuals.bg_stroke,
                egui::StrokeKind::Inside,
            );
        }
        let indent = ui.spacing().indent;
        let text = egui::WidgetText::from(egui::RichText::new(&pane.title).heading()).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            (rect.width() - indent).max(0.0),
            egui::TextStyle::Heading,
        );
        ui.painter().galley(
            egui::pos2(rect.left() + indent, rect.center().y - text.size().y / 2.0),
            text,
            visuals.text_color(),
        );
        let mut arrow = ui.spacing().icon_rectangles(rect).0;
        arrow.set_center(egui::pos2(rect.left() + indent / 2.0, rect.center().y));
        egui::collapsing_header::paint_default_icon(
            ui,
            if expanded { 1.0 } else { 0.0 },
            &response.clone().with_new_rect(arrow),
        );
    }
    response
}

enum XAxis<'a> {
    Numeric,
    Time,
    LinkedTime(egui::Id, &'a RangeInclusive<f64>),
}

fn show_pane(
    ui: &mut egui::Ui,
    plots: &PlotState,
    pane: &PlotPane,
    plot_id: egui::Id,
    axis: XAxis<'_>,
    height: f32,
    allow_scroll: bool,
) {
    let temporal = !matches!(axis, XAxis::Numeric);
    let width = ui.available_width();
    let mut plot = Plot::new(plot_id)
        .id(plot_id)
        .legend(Legend::default().position(Corner::LeftTop))
        .label_formatter(|_| None)
        .height(height)
        .allow_scroll(allow_scroll);
    if temporal {
        plot = plot
            .x_grid_spacer(egui_plot::uniform_grid_spacer(time_grid_steps))
            .custom_x_axes(vec![
                egui_plot::AxisHints::new_x()
                    .formatter(move |mark, range| format_x_mark(mark, range, width))
                    .label_spacing(100.0..=130.0),
            ]);
    }
    if let XAxis::LinkedTime(group, range) = axis {
        plot = plot
            .link_axis(group, [true, false])
            .include_x(*range.start())
            .include_x(*range.end());
    }
    let axis_id = plot_id.with("temporal");
    let stacked = plots.panes().len() > 1;
    let changed_axis = ui.data_mut(|data| {
        let previous = data.get_temp::<(bool, bool)>(axis_id);
        data.insert_temp(axis_id, (temporal, stacked));
        previous.is_some_and(|(was_temporal, was_stacked)| {
            (stacked || was_stacked) && was_temporal != temporal
        })
    });
    if changed_axis && let Some(mut memory) = PlotMemory::load(ui.ctx(), plot_id) {
        // Discard a zoom in the old coordinate system while retaining Y and legend state.
        memory.auto_bounds.x = true;
        memory.store(ui.ctx(), plot_id);
    }

    let response = plot.show(ui, |plot_ui| {
        for (name, series) in pane_series(plots, pane) {
            for range in series.segments() {
                let unit = series.sample_unit(range.start);
                let label = if unit.is_empty() {
                    name.clone()
                } else {
                    format!("{name} [{unit}]")
                };
                let single = range.len() == 1;
                let id = (name, unit);
                let points: PlotPoints = range.map(|i| series.points[i].xy).collect();
                let color = curve_color(series);
                if single {
                    plot_ui.points(Points::new(label, points).id(id).color(color).radius(2.0));
                } else {
                    plot_ui.line(
                        Line::new(label, points)
                            .id(id)
                            .color(color)
                            .allow_hover(false),
                    );
                }
            }
        }
    });
    if response.response.contains_pointer()
        && !ui.input(|i| i.pointer.any_down())
        && let Some(pointer) = ui.input(|i| i.pointer.hover_pos())
        && response.transform.frame().contains(pointer)
    {
        let hidden = PlotMemory::load(ui.ctx(), plot_id)
            .map(|m| m.hidden_items)
            .unwrap_or_default();
        if let Some((name, unit, sample)) = nearest_in_series(
            pane_series(plots, pane),
            &response.transform,
            pointer,
            &hidden,
            12.0,
        ) && let Some(text) = sample_text(name, unit, sample)
        {
            ui.painter().circle_stroke(
                response.transform.position_from_point(&sample.xy.into()),
                4.0,
                egui::Stroke::new(1.5, curve_color(&plots.series[name])),
            );
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                response.response.layer_id,
                response.response.id,
                egui::PopupAnchor::Pointer,
            )
            .gap(12.0)
            .show(|ui| ui.label(text));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{plots::PlotCommand, tcp_client::Measurement};
    use std::sync::Arc;

    fn frame(
        ctx: &egui::Context,
        plots: &PlotState,
        height: f32,
        events: Vec<egui::Event>,
    ) -> (egui::Id, Vec<egui::Shape>) {
        let mut parent = egui::Id::NULL;
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(850.0, height),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    parent = ui.scope_id();
                    show_panes(ui, plots);
                });
            },
        );
        fn collect(shape: &egui::Shape, dest: &mut Vec<egui::Shape>) {
            match shape {
                egui::Shape::Vec(children) => {
                    children.iter().for_each(|shape| collect(shape, dest))
                }
                _ => dest.push(shape.clone()),
            }
        }
        let mut shapes = Vec::new();
        for shape in &output.shapes {
            collect(&shape.shape, &mut shapes);
        }
        output.drop_without_applying_deltas();
        (parent, shapes)
    }

    fn add_pane(plots: &mut PlotState, id: &str) {
        plots
            .apply(PlotCommand::PaneAdd {
                id: id.into(),
                title: id.into(),
            })
            .unwrap();
    }

    fn click_header(ctx: &egui::Context, plots: &PlotState, height: f32, index: usize) {
        let (parent, _) = frame(ctx, plots, height, vec![]);
        let id = pane_plot_id(parent, &plots.panes()[index]).with("header");
        let pos = ctx.read_response(id).unwrap().rect.center();
        frame(ctx, plots, height, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                ctx,
                plots,
                height,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        // Let egui register the new header rectangles after the stack reflows.
        frame(ctx, plots, height, vec![]);
        frame(ctx, plots, height, vec![]);
    }

    fn observation(plots: &mut PlotState, key: &str, seconds: u64, value: f64) {
        assert!(
            plots
                .measurement(Measurement {
                    key: key.into(),
                    completed_at_unix_ms: seconds * 1000,
                    reading: Reading::Value {
                        value: ScalarValue::Float(value),
                        unit: "V".into(),
                    },
                })
                .is_empty()
        );
    }

    fn bind_curve(plots: &mut PlotState, name: &str, pane: &str) {
        for command in [
            PlotCommand::Add {
                name: name.into(),
                unit: "V".into(),
            },
            PlotCommand::Bind {
                name: name.into(),
                key: name.into(),
            },
            PlotCommand::SetPane {
                name: name.into(),
                id: pane.into(),
            },
            PlotCommand::SetColor {
                name: name.into(),
                color: Some([229, 115, 115]),
            },
        ] {
            plots.apply(command).unwrap();
        }
    }

    #[test]
    fn every_header_toggles_independently_and_releases_height() {
        let ctx = egui::Context::default();
        let mut plots = PlotState::default();
        add_pane(&mut plots, "power");
        add_pane(&mut plots, "room");
        let height = 900.0;
        frame(&ctx, &plots, height, vec![]);
        let (parent, _) = frame(&ctx, &plots, height, vec![]);
        let ids: Vec<_> = plots
            .panes()
            .iter()
            .map(|pane| pane_plot_id(parent, pane))
            .collect();
        let plot_rect = |index: usize| {
            *PlotMemory::load(&ctx, ids[index])
                .unwrap()
                .transform()
                .frame()
        };
        let header_rect = |index: usize| ctx.read_response(ids[index].with("header")).unwrap().rect;

        // All three plots exist and are below their respective headings.
        for index in 0..3 {
            assert!(header_rect(index).bottom() < plot_rect(index).top());
        }
        let initial_main = plot_rect(0);
        let initial_power = plot_rect(1);
        click_header(&ctx, &plots, height, 0);
        assert_eq!(plot_rect(0), initial_main);
        assert!(plot_rect(1).height() > initial_power.height());
        assert!(header_rect(1).top() - header_rect(0).bottom() < 12.0);
        assert!((plot_rect(1).height() - plot_rect(2).height()).abs() < 1.0);

        click_header(&ctx, &plots, height, 1);
        assert!(plot_rect(2).height() > 2.0 * initial_power.height());
        let tall_room = plot_rect(2);
        click_header(&ctx, &plots, height, 2);
        assert_eq!(plot_rect(2), tall_room);
        for index in 1..3 {
            assert!(header_rect(index).top() - header_rect(index - 1).bottom() < 12.0);
        }
        click_header(&ctx, &plots, height, 0);
        assert!(plot_rect(0).height() > 2.0 * initial_main.height());
        assert_eq!(plot_rect(2), tall_room);
        assert!(header_rect(2).bottom() <= height);
    }

    #[test]
    fn pane_collapse_survives_rename_and_duplicate_add_but_not_replacement() {
        let ctx = egui::Context::default();
        let mut plots = PlotState::default();
        add_pane(&mut plots, "power");
        let height = 720.0;
        frame(&ctx, &plots, height, vec![]);
        let (parent, _) = frame(&ctx, &plots, height, vec![]);
        let power_id = pane_plot_id(parent, &plots.panes()[1]);
        let initial = *PlotMemory::load(&ctx, power_id)
            .unwrap()
            .transform()
            .frame();
        click_header(&ctx, &plots, height, 1);
        plots
            .apply(PlotCommand::PaneRename {
                id: "power".into(),
                title: "New heading".into(),
            })
            .unwrap();
        add_pane(&mut plots, "power");
        let (_, shapes) = frame(&ctx, &plots, height, vec![]);
        assert!(
            shapes
                .iter()
                .any(|shape| matches!(shape, egui::Shape::Text(text)
            if text.galley.job.text == "New heading"))
        );
        assert_eq!(
            *PlotMemory::load(&ctx, power_id)
                .unwrap()
                .transform()
                .frame(),
            initial
        );

        // Both GUI commands can be applied before the next paint.
        plots
            .apply(PlotCommand::PaneRemove { id: "power".into() })
            .unwrap();
        add_pane(&mut plots, "power");
        assert_eq!(pane_plot_id(parent, &plots.panes()[1]), power_id);
        frame(&ctx, &plots, height + 80.0, vec![]);
        assert!(
            PlotMemory::load(&ctx, power_id)
                .unwrap()
                .transform()
                .frame()
                .height()
                > initial.height()
        );
    }

    #[test]
    fn collapse_skips_plot_and_hover_but_preserves_history_legend_and_y() {
        let ctx = egui::Context::default();
        let mut plots = PlotState::default();
        bind_curve(&mut plots, "Visible", MAIN_PANE);
        bind_curve(&mut plots, "Hidden", MAIN_PANE);
        let time = 1_794_565_335;
        observation(&mut plots, "Visible", time, 25.0);
        observation(&mut plots, "Hidden", time, 28.0);
        let (parent, _) = frame(&ctx, &plots, 700.0, vec![]);
        let id = pane_plot_id(parent, &plots.panes()[0]);
        let mut memory = PlotMemory::load(&ctx, id).unwrap();
        let hidden = ItemId::new((&String::from("Hidden"), "V"));
        memory.hidden_items.insert(hidden);
        let mut bounds = *memory.bounds();
        bounds.set_y(&PlotBounds::from_min_max([0.0, 10.0], [1.0, 40.0]));
        memory.set_bounds(bounds);
        memory.auto_bounds.y = false;
        memory.store(&ctx, id);
        click_header(&ctx, &plots, 700.0, 0);
        let memory = PlotMemory::load(&ctx, id).unwrap();
        observation(&mut plots, "Visible", time + 10, 26.0);
        observation(&mut plots, "Visible", time + 20, 27.0);
        let (_, shapes) = frame(
            &ctx,
            &plots,
            380.0,
            vec![egui::Event::PointerMoved(
                memory
                    .transform()
                    .position_from_point(&[time as f64, 25.0].into()),
            )],
        );
        assert_eq!(
            PlotMemory::load(&ctx, id).unwrap().transform().frame(),
            memory.transform().frame()
        );
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
            if text.galley.job.text.contains("Visible") || text.galley.job.text.contains("Hidden"))));
        let curve = &plots.series["Visible"];
        assert_eq!(curve.points.len(), 3);
        assert_eq!(curve.key.as_deref(), Some("Visible"));
        assert_eq!(curve.color(), Some([229, 115, 115]));
        click_header(&ctx, &plots, 380.0, 0);
        let reopened = PlotMemory::load(&ctx, id).unwrap();
        assert_eq!(reopened.bounds().range_y(), 10.0..=40.0);
        assert!(!reopened.auto_bounds.y);
        assert!(reopened.hidden_items.contains(&hidden));
        assert!(reopened.bounds().range_x().contains(&((time + 20) as f64)));
        let (_, shapes) = frame(&ctx, &plots, 380.0, vec![]);
        for label in ["Visible [V]", "Hidden [V]"] {
            assert!(shapes.iter().any(
                |shape| matches!(shape, egui::Shape::Text(text) if text.galley.job.text == label)
            ));
        }
    }

    #[test]
    fn first_time_pane_rejoins_the_latest_x_zoom_from_the_only_open_time_pane() {
        let ctx = egui::Context::default();
        let mut plots = PlotState::default();
        add_pane(&mut plots, "thermal");
        add_pane(&mut plots, "numeric");
        bind_curve(&mut plots, "A", MAIN_PANE);
        bind_curve(&mut plots, "B", "thermal");
        let time = 1_794_565_335;
        for offset in [0, 30, 60] {
            observation(&mut plots, "A", time + offset, 25.0);
            observation(&mut plots, "B", time + offset + 45, 80.0);
        }
        plots
            .apply(PlotCommand::Point {
                name: "Manual".into(),
                time: 5.0,
                value: 10.0,
            })
            .unwrap();
        plots
            .apply(PlotCommand::SetPane {
                name: "Manual".into(),
                id: "numeric".into(),
            })
            .unwrap();
        let height = 900.0;
        let (parent, _) = frame(&ctx, &plots, height, vec![]);
        let memory = |index: usize| {
            PlotMemory::load(&ctx, pane_plot_id(parent, &plots.panes()[index])).unwrap()
        };
        let original = memory(0).bounds().range_x();
        let numeric = memory(2).bounds().range_x();
        click_header(&ctx, &plots, height, 0);
        let pointer = memory(1).transform().frame().center();
        frame(
            &ctx,
            &plots,
            height,
            vec![egui::Event::PointerMoved(pointer), egui::Event::Zoom(2.0)],
        );
        frame(&ctx, &plots, height, vec![]);
        let zoomed = memory(1).bounds().range_x();
        assert_ne!(zoomed, original);
        assert_eq!(memory(0).bounds().range_x(), original);
        click_header(&ctx, &plots, height, 0);
        assert_eq!(memory(0).bounds().range_x(), zoomed);
        assert_eq!(memory(1).bounds().range_x(), zoomed);
        assert_eq!(memory(2).bounds().range_x(), numeric);
        assert!(memory(0).auto_bounds.y);
        assert!(!memory(1).auto_bounds.y);
    }

    #[test]
    fn panes_keep_independent_legends_and_use_the_same_color_for_strokes_and_hover() {
        let ctx = egui::Context::default();
        let mut plots = PlotState::default();
        for command in [
            PlotCommand::PaneAdd {
                id: "power".into(),
                title: "Heater power".into(),
            },
            PlotCommand::Add {
                name: "Temperature".into(),
                unit: "degC".into(),
            },
            PlotCommand::Add {
                name: "Power".into(),
                unit: "%".into(),
            },
            PlotCommand::SetPane {
                name: "Power".into(),
                id: "power".into(),
            },
            PlotCommand::SetColor {
                name: "Power".into(),
                color: Some([229, 115, 115]),
            },
        ] {
            plots.apply(command).unwrap();
        }
        for (name, time, value) in [
            ("Temperature", 20.0, 27.0),
            ("Power", 1.0, 55.0),
            ("Power", 2.0, 60.0),
        ] {
            plots
                .apply(PlotCommand::Point {
                    name: name.into(),
                    time,
                    value,
                })
                .unwrap();
        }
        plots
            .apply(PlotCommand::Bind {
                name: "Power".into(),
                key: "power".into(),
            })
            .unwrap();
        plots
            .apply(PlotCommand::Point {
                name: "Power".into(),
                time: 3.0,
                value: 65.0,
            })
            .unwrap();

        frame(&ctx, &plots, 700.0, vec![]);
        let (parent, shapes) = frame(&ctx, &plots, 700.0, vec![]);
        let main_id = pane_plot_id(parent, &plots.panes()[0]);
        let power_id = pane_plot_id(parent, &plots.panes()[1]);
        let mut main = PlotMemory::load(&ctx, main_id).unwrap();
        let power = PlotMemory::load(&ctx, power_id).unwrap();
        assert_ne!(main_id, power_id);
        assert!(main.transform().frame().bottom() < power.transform().frame().top());
        assert!(main.bounds().max()[1] < power.bounds().min()[1]);
        let legend_in = |label: &str, memory: &PlotMemory| {
            shapes.iter().any(|shape| {
                matches!(shape, egui::Shape::Text(text)
                if text.galley.job.text == label && memory.transform().frame().contains(text.pos))
            })
        };
        assert!(legend_in("Temperature [degC]", &main));
        assert!(!legend_in("Temperature [degC]", &power));
        assert!(legend_in("Power [%]", &power));
        assert!(!legend_in("Power [%]", &main));

        let color = egui::Color32::from_rgb(229, 115, 115);
        assert!(
            shapes
                .iter()
                .any(|shape| matches!(shape, egui::Shape::Path(path)
            if path.stroke.color == egui::epaint::ColorMode::Solid(color)))
        );
        let point = power.transform().position_from_point(&[3.0, 65.0].into());
        assert!(
            shapes
                .iter()
                .any(|shape| matches!(shape, egui::Shape::Circle(circle)
            if circle.fill == color && circle.center.distance(point) < 1.0))
        );

        // Even a matching hidden legend ID in main has no effect on the power plot.
        main.hidden_items
            .insert(ItemId::new((&String::from("Power"), "%")));
        main.store(&ctx, main_id);
        plots
            .apply(PlotCommand::PaneRename {
                id: "power".into(),
                title: "Power history".into(),
            })
            .unwrap();
        assert_eq!(pane_plot_id(parent, &plots.panes()[1]), power_id);
        frame(&ctx, &plots, 700.0, vec![egui::Event::PointerMoved(point)]);
        let (_, shapes) = frame(&ctx, &plots, 700.0, vec![]);
        let mut tooltip = false;
        let mut marker = false;
        for shape in shapes {
            match shape {
                egui::Shape::Text(text) if text.galley.job.text == "Power\nx = 3\n65 %" => {
                    tooltip = true
                }
                egui::Shape::Circle(circle)
                    if circle.radius == 4.0
                        && circle.stroke.color == color
                        && circle.center.distance(point) < 1.0 =>
                {
                    marker = true
                }
                _ => {}
            }
        }
        assert!(tooltip);
        assert!(marker);
        let mut power = PlotMemory::load(&ctx, power_id).unwrap();
        power
            .hidden_items
            .insert(ItemId::new((&String::from("Power"), "%")));
        power.store(&ctx, power_id);
        let (_, shapes) = frame(&ctx, &plots, 700.0, vec![]);
        assert!(
            !shapes
                .iter()
                .any(|shape| matches!(shape, egui::Shape::Text(text)
            if text.galley.job.text.contains("x = 3")))
        );
        plots
            .apply(PlotCommand::SetColor {
                name: "Power".into(),
                color: None,
            })
            .unwrap();
        assert_eq!(
            curve_color(&plots.series["Power"]),
            egui::Color32::from_rgb(186, 230, 126)
        );
    }

    #[test]
    fn only_observation_panes_share_x_and_the_stack_can_scroll_to_the_last_pane() {
        let ctx = egui::Context::default();
        let mut plots = PlotState::default();
        for pane in ["thermal", "manual", "empty", "last"] {
            plots
                .apply(PlotCommand::PaneAdd {
                    id: pane.into(),
                    title: pane.into(),
                })
                .unwrap();
        }
        let time = 1_794_565_335_000_u64;
        for (name, pane, offset, value) in [("A", "main", 0, 20.0), ("B", "thermal", 60_000, 500.0)]
        {
            for command in [
                PlotCommand::Add {
                    name: name.into(),
                    unit: "V".into(),
                },
                PlotCommand::Bind {
                    name: name.into(),
                    key: name.into(),
                },
                PlotCommand::SetPane {
                    name: name.into(),
                    id: pane.into(),
                },
            ] {
                plots.apply(command).unwrap();
            }
            for delta in [0, 30_000] {
                plots.measurement(Measurement {
                    key: name.into(),
                    completed_at_unix_ms: time + offset + delta,
                    reading: Reading::Value {
                        value: ScalarValue::Float(value),
                        unit: "V".into(),
                    },
                });
            }
        }
        plots
            .apply(PlotCommand::Point {
                name: "Manual".into(),
                time: 9.0,
                value: 10.0,
            })
            .unwrap();
        plots
            .apply(PlotCommand::SetPane {
                name: "Manual".into(),
                id: "manual".into(),
            })
            .unwrap();
        frame(&ctx, &plots, 690.0, vec![]);
        let (parent, _) = frame(&ctx, &plots, 690.0, vec![]);
        let memory =
            |index| PlotMemory::load(&ctx, pane_plot_id(parent, &plots.panes()[index])).unwrap();
        assert_eq!(memory(0).bounds().range_x(), memory(1).bounds().range_x());
        assert!(
            memory(0)
                .bounds()
                .range_x()
                .contains(&((time + 90_000) as f64 / 1000.0))
        );
        assert!(memory(0).bounds().max()[1] < memory(1).bounds().min()[1]);
        assert!(memory(2).bounds().range_x().contains(&9.0));
        assert!(memory(2).bounds().max()[0] < 100.0);
        assert!(memory(3).bounds().is_valid());
        assert!(memory(4).transform().frame().top() > 690.0);

        let point = memory(1).transform().frame().center();
        let zoom_before = memory(1).bounds().range_x();
        frame(
            &ctx,
            &plots,
            690.0,
            vec![egui::Event::PointerMoved(point), egui::Event::Zoom(2.0)],
        );
        frame(&ctx, &plots, 690.0, vec![]);
        assert_ne!(memory(1).bounds().range_x(), zoom_before);
        assert_eq!(memory(0).bounds().range_x(), memory(1).bounds().range_x());
        assert!(memory(0).auto_bounds.y);
        assert!(!memory(1).auto_bounds.y);

        click_header(&ctx, &plots, 690.0, 0);
        assert!(memory(4).transform().frame().bottom() > 690.0);
        frame(
            &ctx,
            &plots,
            690.0,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -1800.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            }],
        );
        for _ in 0..15 {
            frame(&ctx, &plots, 690.0, vec![]);
        }
        assert!(memory(4).transform().frame().bottom() <= 690.0);
    }

    #[test]
    fn time_labels_validate_range_and_show_date_and_subseconds() {
        for bad in [f64::NAN, f64::INFINITY, f64::MAX, -1.0] {
            assert!(local_time(bad).is_none());
        }
        assert!(measurement_time(u64::MAX).is_none());
        assert!(measurement_time(1794565335123).unwrap().contains(".123"));
        let mark = GridMark {
            value: 1794565335.0,
            step_size: 1.0,
        };
        assert!(format_x_mark(mark, &(1794500000.0..=1794800000.0), 800.0).contains("2026"));
        assert!(format_x_mark(mark, &(mark.value..=mark.value + 100.0), 520.0).is_empty());
        assert_eq!(
            format_x_mark(mark, &(mark.value - 100.0..=mark.value + 100.0), 800.0).len(),
            8
        );
        let fractional = GridMark {
            value: mark.value + 0.5,
            step_size: 2.5,
        };
        assert!(
            format_x_mark(fractional, &(mark.value - 10.0..=mark.value + 10.0), 800.0)
                .ends_with(".500")
        );
        let dated = format_x_mark(mark, &(mark.value - 86400.0..=mark.value + 86400.0), 800.0);
        assert!(
            dated.ends_with(
                &local_time(mark.value)
                    .unwrap()
                    .format("%H:%M:%S")
                    .to_string()
            )
        );
        assert_eq!(dated.lines().count(), 2);
    }
    #[test]
    fn tooltip_preserves_integer_and_rejects_invalid_and_boolean_samples() {
        let mut sample = PlotSample {
            xy: [1.0, 2.0],
            break_before: true,
            measurement: None,
        };
        for value in [ScalarValue::Integer(i64::MAX), ScalarValue::Float(68.4)] {
            sample.measurement = Some(Arc::new(Measurement {
                key: "a".into(),
                completed_at_unix_ms: 1234,
                reading: Reading::Value {
                    value,
                    unit: "degC".into(),
                },
            }));
            let text = sample_text("Heater", "", &sample).unwrap();
            assert!(text.contains(&scalar_text(&value)) && text.contains("degC"));
        }
        Arc::make_mut(sample.measurement.as_mut().unwrap()).reading = Reading::Value {
            value: ScalarValue::Boolean(true),
            unit: String::new(),
        };
        assert!(sample_text("a", "", &sample).is_none());
        sample.measurement = None;
        sample.xy[1] = f64::NAN;
        assert!(sample_text("a", "", &sample).is_none());
    }
    #[test]
    fn nearest_is_by_distance_ignores_hidden_curves_and_does_not_bridge_gaps() {
        let mut plots = PlotState::default();
        let transform = PlotTransform::new(
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 100.0)),
            egui_plot::PlotBounds::from_min_max([0.0, 0.0], [100.0, 100.0]),
            false,
        );
        let mut hidden = ItemIdSet::default();
        assert!(
            nearest_sample(&plots, &transform, egui::pos2(50.0, 50.0), &hidden, 10.0).is_none()
        );
        for (name, x) in [("a", 50.0), ("z", 55.0)] {
            plots
                .apply(PlotCommand::Point {
                    name: name.into(),
                    time: x,
                    value: 50.0,
                })
                .unwrap();
        }
        assert_eq!(
            nearest_sample(&plots, &transform, egui::pos2(50.0, 50.0), &hidden, 10.0)
                .unwrap()
                .0,
            "a"
        );
        hidden.insert(ItemId::new(("a", "")));
        assert_eq!(
            nearest_sample(&plots, &transform, egui::pos2(50.0, 50.0), &hidden, 10.0)
                .unwrap()
                .0,
            "z"
        );
        assert!(nearest_sample(&plots, &transform, egui::pos2(0.0, 0.0), &hidden, 10.0).is_none());
        plots
            .apply(PlotCommand::Point {
                name: "z".into(),
                time: 95.0,
                value: 50.0,
            })
            .unwrap();
        plots.series.get_mut("z").unwrap().points[1].break_before = true;
        assert!(
            nearest_sample(&plots, &transform, egui::pos2(75.0, 50.0), &hidden, 10.0).is_none()
        );
        hidden.insert(ItemId::new(("z", "")));
        assert!(
            nearest_sample(&plots, &transform, egui::pos2(95.0, 50.0), &hidden, 10.0).is_none()
        );
        assert!(!time_axis(&plots));
    }
}
