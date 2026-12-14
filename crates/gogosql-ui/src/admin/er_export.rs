//! Text exports of the ER diagram: Mermaid, PlantUML, Graphviz DOT and a
//! draw.io (diagrams.net) file keeping the boxes where the user put them, plus the saved layout
//! file (positions, colours, notes) that "Open layout" reads back.

use crate::documents::er_diagram::{ErTable, Relation};
use crate::theme::{PRINT as P, css};
use serde::{Deserialize, Serialize};

/// The text formats the diagram exports to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Mermaid,
    PlantUml,
    Dot,
    DrawIo,
}

impl TextFormat {
    pub const ALL: [TextFormat; 4] = [Self::Mermaid, Self::PlantUml, Self::Dot, Self::DrawIo];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mermaid => "Mermaid",
            Self::PlantUml => "PlantUML",
            Self::Dot => "Graphviz DOT",
            Self::DrawIo => "draw.io",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mermaid => "mmd",
            Self::PlantUml => "puml",
            Self::Dot => "dot",
            Self::DrawIo => "drawio",
        }
    }

    pub fn render(self, tables: &[ErTable], relations: &[Relation]) -> String {
        match self {
            Self::Mermaid => mermaid(tables, relations),
            Self::PlantUml => plantuml(tables, relations),
            Self::Dot => dot(tables, relations),
            Self::DrawIo => drawio(tables, relations),
        }
    }
}

fn ident(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The identifier of table `i` in a diagram: its position makes it unique (two names that
/// sanitize alike, or one name in two schemas, stay apart) and starts it with a letter; the
/// sanitized name follows to keep the text readable. The real name goes in the label.
fn table_id(i: usize, t: &ErTable) -> String {
    format!("t{i}_{}", ident(&t.definition.name))
}

/// The name a diagram shows for a table: `schema.name` when the schema is known.
fn table_label(t: &ErTable) -> String {
    let d = &t.definition;
    match d.schema_name.as_deref().filter(|s| !s.is_empty()) {
        Some(schema) => format!("{schema}.{}", d.name),
        None => d.name.clone(),
    }
}

/// The DOT port of column `name` in `t`: its position, which no name can make collide.
fn port(t: &ErTable, name: &str) -> String {
    let j = t
        .definition
        .columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case(name))
        .unwrap_or(0);
    format!("c{j}")
}

fn type_word(s: &str) -> String {
    let w: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if w.is_empty() { "unknown".into() } else { w }
}

use gogosql_transfer::formats::html::escape_html as xml;

/// Whether the foreign key's columns are nullable (an optional relation) — the "zero or one"
/// end of Crow's foot.
fn optional(tables: &[ErTable], r: &Relation) -> bool {
    let from = &tables[r.from].definition;
    r.pairs.iter().any(|(c, _)| {
        from.columns
            .iter()
            .any(|x| x.name.eq_ignore_ascii_case(c) && x.is_nullable)
    })
}

fn mermaid(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut s = String::from("erDiagram\n");
    for (i, t) in tables.iter().enumerate() {
        let d = &t.definition;
        s.push_str(&format!(
            "    {}[\"{}\"] {{\n",
            table_id(i, t),
            table_label(t).replace('"', "'")
        ));
        let fk: Vec<&str> = d
            .foreign_keys
            .iter()
            .flat_map(|f| f.columns.iter().map(String::as_str))
            .collect();
        // Attribute names must be unique in an entity: a name that `ident` makes equal to an
        // earlier one gets a number, and the real name stays readable in the comment.
        let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
        for c in &d.columns {
            let base = ident(&c.name);
            let mut name = base.clone();
            let mut n = 2;
            while !used.insert(name.to_ascii_lowercase()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            let mut keys = Vec::new();
            if c.is_primary_key {
                keys.push("PK");
            }
            if fk.iter().any(|f| f.eq_ignore_ascii_case(&c.name)) {
                keys.push("FK");
            }
            let comment = if name == c.name {
                String::new()
            } else {
                format!(" \"{}\"", c.name.replace('"', "'"))
            };
            s.push_str(&format!(
                "        {} {name}{}{comment}\n",
                type_word(&c.type_name),
                if keys.is_empty() {
                    String::new()
                } else {
                    format!(" {}", keys.join(","))
                }
            ));
        }
        s.push_str("    }\n");
    }
    for r in relations {
        let left = if optional(tables, r) { "|o" } else { "||" };
        s.push_str(&format!(
            "    {} {left}--o{{ {} : \"{}\"\n",
            table_id(r.to, &tables[r.to]),
            table_id(r.from, &tables[r.from]),
            r.name.replace('"', "'")
        ));
    }
    s
}

/// A name as PlantUML text: line breaks become spaces, and the quote and braces that would end
/// the entity's string or block are written as Unicode escapes, so any name gives a valid file.
fn puml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' | '{' | '}' => out.push_str(&format!("<U+{:04X}>", c as u32)),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn plantuml(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut s = String::from("@startuml\nhide circle\nskinparam linetype ortho\n\n");
    for (i, t) in tables.iter().enumerate() {
        let d = &t.definition;
        s.push_str(&format!(
            "entity \"{}\" as {} {{\n",
            puml(&table_label(t)),
            table_id(i, t)
        ));
        let (keys, rest): (Vec<_>, Vec<_>) = d.columns.iter().partition(|c| c.is_primary_key);
        for c in &keys {
            s.push_str(&format!("  * {} : {}\n", puml(&c.name), puml(&c.type_name)));
        }
        if !keys.is_empty() {
            s.push_str("  --\n");
        }
        for c in rest {
            s.push_str(&format!(
                "  {}{} : {}\n",
                if c.is_nullable { "" } else { "* " },
                puml(&c.name),
                puml(&c.type_name)
            ));
        }
        s.push_str("}\n\n");
    }
    for r in relations {
        let left = if optional(tables, r) { "|o" } else { "||" };
        s.push_str(&format!(
            "{} {left}--o{{ {}\n",
            table_id(r.to, &tables[r.to]),
            table_id(r.from, &tables[r.from])
        ));
    }
    s.push_str("@enduml\n");
    s
}

fn dot(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut s = String::from(
        "digraph er {\n  graph [rankdir=LR];\n  node [shape=plaintext, fontname=\"Helvetica\"];\n",
    );
    for (i, t) in tables.iter().enumerate() {
        let d = &t.definition;
        s.push_str(&format!(
            "  {} [label=<<table border=\"0\" cellborder=\"1\" cellspacing=\"0\"><tr><td bgcolor=\"{}\"><b>{}</b></td></tr>",
            table_id(i, t),
            css(P.header),
            xml(&table_label(t))
        ));
        for (j, c) in d.columns.iter().enumerate() {
            s.push_str(&format!(
                "<tr><td align=\"left\" port=\"c{j}\">{}{} : {}</td></tr>",
                if c.is_primary_key { "🔑 " } else { "" },
                xml(&c.name),
                xml(&c.type_name)
            ));
        }
        s.push_str("</table>>];\n");
    }
    for r in relations {
        for (from, to) in &r.pairs {
            s.push_str(&format!(
                "  {}:{} -> {}:{} [arrowhead=tee, arrowtail=crow, dir=both];\n",
                table_id(r.from, &tables[r.from]),
                port(&tables[r.from], from),
                table_id(r.to, &tables[r.to]),
                port(&tables[r.to], to)
            ));
        }
    }
    s.push_str("}\n");
    s
}

fn drawio(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut cells = String::new();
    for (i, t) in tables.iter().enumerate() {
        let d = &t.definition;
        let size = t.size();
        cells.push_str(&format!(
            "<mxCell id=\"t{i}\" value=\"{}\" style=\"swimlane;fontStyle=1;childLayout=stackLayout;horizontal=1;startSize=26;fillColor={};strokeColor={};\" vertex=\"1\" parent=\"1\"><mxGeometry x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" as=\"geometry\"/></mxCell>\n",
            xml(&table_label(t)),
            css(P.header),
            css(P.accent),
            t.position.x.round(),
            t.position.y.round(),
            size.x.round(),
            size.y.round()
        ));
        for (j, c) in d.columns.iter().enumerate() {
            cells.push_str(&format!(
                "<mxCell id=\"t{i}c{j}\" value=\"{}{} : {}\" style=\"text;align=left;spacingLeft=6;{}\" vertex=\"1\" parent=\"t{i}\"><mxGeometry y=\"{}\" width=\"{}\" height=\"19\" as=\"geometry\"/></mxCell>\n",
                if c.is_primary_key { "PK " } else { "" },
                xml(&c.name),
                xml(&c.type_name),
                if c.is_primary_key { "fontStyle=1;" } else { "" },
                26 + j * 19,
                size.x.round()
            ));
        }
    }
    for (k, r) in relations.iter().enumerate() {
        cells.push_str(&format!(
            "<mxCell id=\"r{k}\" value=\"{}\" style=\"edgeStyle=entityRelationEdgeStyle;endArrow=ERmandOne;startArrow=ERmany;\" edge=\"1\" parent=\"1\" source=\"t{}\" target=\"t{}\"><mxGeometry relative=\"1\" as=\"geometry\"/></mxCell>\n",
            xml(&r.name),
            r.from,
            r.to
        ));
    }
    format!(
        "<mxfile host=\"GoGoSql\"><diagram name=\"ER\"><mxGraphModel><root><mxCell id=\"0\"/><mxCell id=\"1\" parent=\"0\"/>\n{cells}</root></mxGraphModel></diagram></mxfile>\n"
    )
}

/// A note on the diagram.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErNote {
    pub x: f32,
    pub y: f32,
    pub text: String,
}

/// One table's place and colour in a saved layout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErPlacement {
    pub key: String,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub color: Option<[u8; 3]>,
}

/// The layout file (`.ggser`): enough to put a diagram of the same tables back as it was.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ErLayout {
    #[serde(default)]
    pub tables: Vec<ErPlacement>,
    #[serde(default)]
    pub notes: Vec<ErNote>,
    #[serde(default)]
    pub notation: String,
    #[serde(default)]
    pub keys_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plantuml_names_never_end_the_string_or_the_block() {
        let name = "odd\"name}\n{x";
        let text = puml(name);
        assert!(!text.contains(['"', '{', '}', '\n']), "{text}");
        assert_eq!(text, "odd<U+0022>name<U+007D> <U+007B>x");
    }

    #[test]
    fn mermaid_attributes_stay_distinct_and_keep_their_real_name() {
        use gogosql_abstractions::{ColumnDefinition, TableDefinition};
        let t = ErTable {
            definition: TableDefinition {
                name: "t".into(),
                columns: vec![
                    ColumnDefinition::new("a-b", "int"),
                    ColumnDefinition::new("a_b", "int"),
                    ColumnDefinition::new("città", "text"),
                ],
                ..TableDefinition::default()
            },
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
            position: egui::Pos2::ZERO,
        };
        let text = TextFormat::Mermaid.render(&[t], &[]);
        assert!(text.contains(" a_b \"a-b\""), "{text}");
        assert!(text.contains(" a_b_2 \"a_b\""), "{text}");
        assert!(text.contains("citt_ \"città\""), "{text}");
    }

    #[test]
    fn colliding_names_stay_distinct_tables() {
        use gogosql_abstractions::{ColumnDefinition, TableDefinition};
        let table = |schema: &str, name: &str| ErTable {
            definition: TableDefinition {
                name: name.into(),
                schema_name: Some(schema.into()),
                columns: vec![ColumnDefinition::new("id", "int")],
                ..TableDefinition::default()
            },
            rules: gogosql_sql::identifiers::IdentifierRules::CASE_INSENSITIVE,
            position: egui::Pos2::ZERO,
        };
        let tables = [
            table("a", "x-y"),
            table("a", "x_y"),
            table("b", "x_y"),
            table("a", "1表"),
        ];
        for format in [TextFormat::Mermaid, TextFormat::PlantUml, TextFormat::Dot] {
            let text = format.render(&tables, &[]);
            for (i, t) in tables.iter().enumerate() {
                assert!(text.contains(&table_id(i, t)), "{text}");
            }
            assert!(text.contains("b.x_y"), "{text}");
        }
        let ids: std::collections::HashSet<_> = tables
            .iter()
            .enumerate()
            .map(|(i, t)| table_id(i, t))
            .collect();
        assert_eq!(ids.len(), tables.len());
        assert!(ids.iter().all(|id| id.starts_with('t')));
    }
}
