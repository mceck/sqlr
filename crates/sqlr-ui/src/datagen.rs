//! The column table of the test-data generator (spec §8.6): per column, the generator, its
//! options, how often it is NULL and whether values must be unique.

use egui::{ComboBox, DragValue, RichText, TextEdit, WidgetInfo, WidgetType};
use sqlr_core::datagen::{date_text, parse_date, parse_timestamp, timestamp_text};
use sqlr_core::{ColumnGen, Generator, TableRef};

use crate::theme::{self, Spacing};

/// A table whose values a column can take, whether or not the column is a real foreign
/// key: "fill this column with a value from table x, column y".
#[derive(Clone, Debug, PartialEq)]
pub struct LookupTable {
    /// The table the values come from.
    pub table: TableRef,
    /// Its columns, in ordinal order.
    pub columns: Vec<String>,
}

/// What the table shows of a column beside its generator.
#[derive(Clone, Debug, PartialEq)]
pub struct DatagenColumn {
    /// The type name, as the server prints it.
    pub type_name: String,
    /// The column accepts NULL.
    pub nullable: bool,
    /// The generator the column started with, which it gets back when it is included again.
    pub start: Generator,
}

/// Builds the generator a menu entry stands for.
type MakeGenerator = fn() -> Generator;

/// The generator kinds a column can switch to, by label.
const CHOICES: [(&str, MakeGenerator); 21] = [
    ("Sequence", || Generator::Sequence { start: 1, step: 1 }),
    ("Integer range", || Generator::IntRange {
        min: 1,
        max: 100_000,
    }),
    ("Float range", || Generator::FloatRange {
        min: 0.0,
        max: 1000.0,
        decimals: 2,
    }),
    ("Decimal", || Generator::Decimal {
        precision: 10,
        scale: 2,
    }),
    ("Boolean", || Generator::Bool { true_ratio: 0.5 }),
    ("Date", || Generator::DateRange {
        from: 18_000,
        to: 20_500,
    }),
    ("Timestamp", || Generator::TimestampRange {
        from: 1_550_000_000,
        to: 1_750_000_000,
    }),
    ("UUID", || Generator::Uuid),
    ("JSON", || Generator::Json { fields: 3 }),
    ("First name", || Generator::FirstName),
    ("Last name", || Generator::LastName),
    ("Full name", || Generator::FullName),
    ("Email", || Generator::Email),
    ("Phone", || Generator::Phone),
    ("City", || Generator::City),
    ("Country", || Generator::Country),
    ("Company", || Generator::Company),
    ("Lorem", || Generator::Lorem { words: 3 }),
    ("Pattern", || Generator::Pattern("##-??".into())),
    ("One of", || Generator::OneOf(vec!["a".into(), "b".into()])),
    ("Constant", || Generator::Constant(String::new())),
];

/// The label of a generator.
pub fn generator_label(g: &Generator) -> &'static str {
    match g {
        Generator::Sequence { .. } => "Sequence",
        Generator::IntRange { .. } => "Integer range",
        Generator::FloatRange { .. } => "Float range",
        Generator::Decimal { .. } => "Decimal",
        Generator::Bool { .. } => "Boolean",
        Generator::DateRange { .. } => "Date",
        Generator::TimestampRange { .. } => "Timestamp",
        Generator::Uuid => "UUID",
        Generator::Json { .. } => "JSON",
        Generator::FirstName => "First name",
        Generator::LastName => "Last name",
        Generator::FullName => "Full name",
        Generator::Email => "Email",
        Generator::Phone => "Phone",
        Generator::City => "City",
        Generator::Country => "Country",
        Generator::Company => "Company",
        Generator::Lorem { .. } => "Lorem",
        Generator::Pattern(_) => "Pattern",
        Generator::OneOf(_) => "One of",
        Generator::Constant(_) => "Constant",
        Generator::ForeignKey { .. } => "From table",
        Generator::Default => "Database default",
    }
}

/// The label of a lookup table: `schema.table`, or just the name without a schema.
fn table_label(table: &TableRef) -> String {
    match &table.schema {
        Some(schema) if !schema.is_empty() => format!("{schema}.{}", table.name),
        _ => table.name.clone(),
    }
}

/// Whether two references name the same table; the database may be missing from one of
/// them (introspection leaves it out for a foreign key's target).
fn same_table(a: &TableRef, b: &TableRef) -> bool {
    a.name == b.name
        && a.schema == b.schema
        && match (&a.database, &b.database) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

/// The table and column a fresh "From table" generator starts with: the table named after
/// the column without `_id`, else the first one available.
fn lookup_generator(lookups: &[LookupTable], column: &str) -> Generator {
    let stem = column.strip_suffix("_id").unwrap_or(column);
    let source = lookups
        .iter()
        .find(|l| l.table.name.eq_ignore_ascii_case(stem))
        .or_else(|| lookups.first());
    let (table, column) = source.map_or_else(
        || {
            (
                TableRef {
                    database: None,
                    schema: None,
                    name: String::new(),
                },
                String::new(),
            )
        },
        |l| {
            (
                l.table.clone(),
                l.columns.first().cloned().unwrap_or_default(),
            )
        },
    );
    Generator::ForeignKey { table, column }
}

/// `schema.table` or `table` typed by the user, keeping the current database.
fn parse_table(text: &str, current: &TableRef) -> Option<TableRef> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (schema, name) = match text.rsplit_once('.') {
        Some((schema, name)) if !schema.is_empty() && !name.is_empty() => {
            (Some(schema.to_string()), name.to_string())
        }
        _ => (current.schema.clone(), text.to_string()),
    };
    Some(TableRef {
        database: current.database.clone(),
        schema,
        name,
    })
}

/// A text field with a drop-down of known names, for a table or column of a lookup.
fn lookup_name(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut String,
    names: &[String],
    hint: &str,
    browse_label: &str,
    width: f32,
) -> bool {
    let mut changed = false;
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            changed |= ui
                .add(
                    TextEdit::singleline(value)
                        .hint_text(hint)
                        .desired_width((width - 32.0).max(50.0)),
                )
                .changed();
            let browse =
                theme::icons::icon_button(ui, theme::icons::CARET_DOWN, None, browse_label);
            egui::Popup::menu(&browse)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                .show(|ui| {
                    ui.set_min_width(width.min(320.0));
                    egui::ScrollArea::vertical()
                        .max_height(200.0)
                        .show(ui, |ui| {
                            if names.is_empty() {
                                theme::hint(ui, "No names loaded: type one in the field");
                            }
                            for name in names {
                                if ui.selectable_label(name == value, name).clicked() {
                                    *value = name.clone();
                                    changed = true;
                                }
                            }
                        });
                });
        });
    });
    changed
}

/// A date or a time to drag or type as it reads, over the number the generator keeps.
fn moment<'a>(
    value: &'a mut i64,
    prefix: &str,
    text: fn(i64) -> Option<String>,
    parse: fn(&str) -> Option<i64>,
) -> DragValue<'a> {
    DragValue::new(value)
        .prefix(prefix)
        .custom_formatter(move |v, _| text(v as i64).unwrap_or_default())
        .custom_parser(move |typed| parse(typed).map(|v| v as f64))
}

/// Draws one row per column of `columns` (`about`: the same columns in the same order;
/// `lookups`: the tables a "From table" generator can read values from); returns `true` when
/// the user changed something.
pub fn datagen_table(
    ui: &mut egui::Ui,
    columns: &mut [ColumnGen],
    about: &[DatagenColumn],
    lookups: &[LookupTable],
) -> bool {
    let mut changed = false;
    let muted = theme::palette(ui.ctx()).text_muted;
    egui::Grid::new("datagen_columns")
        .num_columns(6)
        .spacing([Spacing::L, Spacing::S])
        .striped(true)
        .show(ui, |ui| {
            for heading in [
                "Include",
                "Type",
                "Generator",
                "Options",
                "NULL %",
                "Unique",
            ] {
                ui.label(RichText::new(heading).strong());
            }
            ui.end_row();
            for (i, (c, about)) in columns.iter_mut().zip(about).enumerate() {
                let name = c.column.clone();
                let mut write = c.generator != Generator::Default;
                let check = ui.checkbox(&mut write, name.as_str());
                check.widget_info(|| {
                    WidgetInfo::selected(WidgetType::Checkbox, true, write, format!("Write {name}"))
                });
                if check.clicked() {
                    changed = true;
                    c.generator = match &about.start {
                        _ if !write => Generator::Default,
                        Generator::Default => Generator::Sequence { start: 1, step: 1 },
                        start => start.clone(),
                    };
                }
                ui.label(RichText::new(&about.type_name).small().color(muted));
                if c.generator == Generator::Default {
                    ui.add_enabled_ui(false, |ui| {
                        ComboBox::from_id_salt(("fixed_generator", i))
                            .selected_text(generator_label(&c.generator))
                            .show_ui(ui, |_| {});
                    });
                } else {
                    ComboBox::from_id_salt(("datagen-kind", i))
                        .selected_text(generator_label(&c.generator))
                        .height(360.0)
                        .show_ui(ui, |ui| {
                            for (label, make) in CHOICES {
                                let current = generator_label(&c.generator) == label;
                                if ui.selectable_label(current, label).clicked() && !current {
                                    c.generator = make();
                                    changed = true;
                                }
                            }
                            let from_table = generator_label(&c.generator) == "From table";
                            if ui.selectable_label(from_table, "From table").clicked()
                                && !from_table
                            {
                                c.generator = lookup_generator(lookups, &name);
                                changed = true;
                            }
                        });
                }
                changed |= options(ui, &mut c.generator, lookups, i);
                let written = c.generator != Generator::Default;
                let mut percent = c.null_ratio * 100.0;
                if ui
                    .add_enabled(
                        written && about.nullable,
                        DragValue::new(&mut percent)
                            .range(0.0..=100.0)
                            .speed(1.0)
                            .suffix(" %")
                            .fixed_decimals(0),
                    )
                    .on_disabled_hover_text(if about.nullable {
                        "The database fills this column"
                    } else {
                        "This column does not accept NULL"
                    })
                    .changed()
                {
                    c.null_ratio = percent / 100.0;
                    changed = true;
                }
                let unique = ui
                    .add_enabled(written, egui::Checkbox::without_text(&mut c.unique))
                    .on_disabled_hover_text("The database fills this column");
                let label = c.column.clone();
                let on = c.unique;
                unique.widget_info(|| {
                    WidgetInfo::selected(
                        WidgetType::Checkbox,
                        written,
                        on,
                        format!("Unique {label}"),
                    )
                });
                changed |= unique.changed();
                ui.end_row();
            }
        });
    changed
}

fn options(ui: &mut egui::Ui, g: &mut Generator, lookups: &[LookupTable], index: usize) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| match g {
        Generator::Sequence { start, step } => {
            changed |= ui.add(DragValue::new(start).prefix("from ")).changed();
            changed |= ui.add(DragValue::new(step).prefix("step ")).changed();
        }
        Generator::IntRange { min, max } => {
            changed |= ui.add(DragValue::new(min).prefix("min ")).changed();
            changed |= ui.add(DragValue::new(max).prefix("max ")).changed();
        }
        Generator::FloatRange { min, max, decimals } => {
            changed |= ui.add(DragValue::new(min).prefix("min ")).changed();
            changed |= ui.add(DragValue::new(max).prefix("max ")).changed();
            changed |= ui
                .add(DragValue::new(decimals).range(0..=10).prefix("dec "))
                .changed();
        }
        Generator::Decimal { precision, scale } => {
            changed |= ui
                .add(DragValue::new(precision).range(1..=30).prefix("p "))
                .changed();
            changed |= ui
                .add(DragValue::new(scale).range(0..=15).prefix("s "))
                .changed();
        }
        Generator::Bool { true_ratio } => {
            changed |= ui
                .add(
                    DragValue::new(true_ratio)
                        .range(0.0..=1.0)
                        .speed(0.01)
                        .prefix("true "),
                )
                .changed();
        }
        Generator::DateRange { from, to } => {
            for (value, prefix) in [(from, "from "), (to, "to ")] {
                let date = moment(value, prefix, date_text, parse_date);
                changed |= ui.add(date).changed();
            }
        }
        Generator::TimestampRange { from, to } => {
            for (value, prefix) in [(from, "from "), (to, "to ")] {
                let time = moment(value, prefix, timestamp_text, parse_timestamp);
                changed |= ui.add(time.speed(3600.0)).changed();
            }
        }
        Generator::Json { fields } => {
            changed |= ui
                .add(DragValue::new(fields).range(0..=20).suffix(" fields"))
                .changed();
        }
        Generator::Lorem { words } => {
            changed |= ui
                .add(DragValue::new(words).range(1..=200).suffix(" words"))
                .changed();
        }
        Generator::Pattern(p) => {
            changed |= ui
                .add(
                    TextEdit::singleline(p)
                        .desired_width(110.0)
                        .hint_text("# digit ? letter * either"),
                )
                .changed();
        }
        Generator::OneOf(options) => {
            // The text stays as typed while the field has the focus: joined again, a comma
            // with nothing after it yet would go away.
            let id = ui.id().with(("one-of", index));
            let typed = ui.data(|d| d.get_temp::<String>(id));
            let mut text = typed
                .filter(|_| ui.memory(|m| m.has_focus(id)))
                .unwrap_or_else(|| options.join(", "));
            let edit = ui.add(
                TextEdit::singleline(&mut text)
                    .id(id)
                    .desired_width(140.0)
                    .hint_text("a, b, c"),
            );
            ui.data_mut(|d| d.insert_temp(id, text.clone()));
            if edit.changed() {
                *options = text
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                changed = true;
            }
        }
        Generator::Constant(text) => {
            changed |= ui
                .add(TextEdit::singleline(text).desired_width(110.0))
                .changed();
        }
        Generator::ForeignKey { table, column } => {
            ui.horizontal(|ui| {
                let mut tables: Vec<String> =
                    lookups.iter().map(|l| table_label(&l.table)).collect();
                let current = table_label(table);
                if !tables.contains(&current) {
                    tables.push(current);
                }
                let mut text = table_label(table);
                if lookup_name(
                    ui,
                    ("lookup-table", index),
                    &mut text,
                    &tables,
                    "schema.table",
                    "Browse tables",
                    150.0,
                ) {
                    if let Some(next) = parse_table(&text, table)
                        && next != *table
                    {
                        // Keep the column when the new table has it; else start from its
                        // first one.
                        if let Some(source) = lookups.iter().find(|l| same_table(&l.table, &next))
                            && !source.columns.iter().any(|c| c == column)
                        {
                            *column = source.columns.first().cloned().unwrap_or_default();
                        }
                        *table = next;
                    }
                    changed = true;
                }
                let mut columns = lookups
                    .iter()
                    .find(|l| same_table(&l.table, table))
                    .map(|l| l.columns.clone())
                    .unwrap_or_default();
                if !columns.contains(column) {
                    columns.push(column.clone());
                }
                let mut text = column.clone();
                if lookup_name(
                    ui,
                    ("lookup-column", index),
                    &mut text,
                    &columns,
                    "column",
                    "Browse columns",
                    100.0,
                ) {
                    *column = text;
                    changed = true;
                }
            });
        }
        _ => {}
    });
    changed
}
