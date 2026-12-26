//! Cooked terminal, explicit refresh, no action dispatch or terminal controls.
use super::super::{Inventory, Selection, access, current, line, observe, text};
use crate::Result;
use std::{
    io::{self, BufRead, Write},
    path::Path,
};

fn display(message: &str) {
    for line in message.lines() {
        println!("{}", line.escape_debug());
    }
}

fn list(inventory: &Inventory, selection: &Selection) {
    println!(
        "Workspace snapshot: name, barrier and mode, state, network, Git (use git to inspect){}",
        selection.filters
    );
    let mut hits = Vec::new();
    selection.results(&inventory.items, &mut hits);
    for hit in &hits {
        let row = &inventory.items[hit.index];
        let marker = if selection.index == Some(hit.index) {
            '>'
        } else {
            ' '
        };
        print!(
            "{marker} {}  {}",
            text(row, "id").escape_debug(),
            line(row).escape_debug()
        );
        if !selection.query.is_empty() {
            let matched = hit.matched(&inventory.items, selection.query.len());
            print!("  {}: [{}]", hit.field.label(), matched.escape_debug());
        }
        println!();
    }
    if inventory.items.is_empty() {
        println!("No workspaces yet. Use bay enroll to create one.");
    } else if hits.is_empty() {
        println!("No matching workspaces. Use / to clear the filter.");
    } else if selection.index.is_none() {
        println!("No selection. Use / followed by a full ID.");
    }
}

pub(in crate::dashboard) fn browse(
    root: &Path,
    mut inventory: Inventory,
    mut selection: Selection,
) -> Result<()> {
    println!("Bay / Read-only library. /text filters by name, ID or entry. / clears. r refreshes.");
    println!(
        "Cycle filters: f state, m mode, v barrier. Inspect history [protected | beginning | manual | automatic | pinned | sessions | issues]."
    );
    list(&inventory, &selection);
    let mut input = String::new();
    let mut stdin = io::stdin().lock();
    loop {
        print!(
            "list | /text | plan | history | git | resources | storage | traffic | recovery | settings | transitions | trials | groups | channels | routes | audit | sealed | r | q > "
        );
        io::stdout().flush()?;
        input.clear();
        if stdin.read_line(&mut input)? == 0 {
            return Ok(());
        }
        let command = input.trim();
        match command {
            "q" | "quit" => return Ok(()),
            "list" | "" => (),
            "r" => inventory.replace(Ok(Inventory::read(root)?), &mut selection, true),
            "f" | "m" | "v" => {
                selection.filters.cycle(command.as_bytes()[0] as char);
                selection.filter(&inventory.items);
            }
            query if query.starts_with('/') => {
                selection.query = query[1..].trim().to_ascii_lowercase();
                if selection.query.is_empty() {
                    selection.filters = Default::default();
                }
                selection.filter(&inventory.items);
            }
            "plan" | "settings" | "routes" | "audit" | "sealed" | "git" | "resources"
            | "storage" | "traffic" | "recovery" | "channels" | "transitions" | "trials"
            | "groups" | "history" | "history sessions" | "history issues"
            | "history protected" | "history pinned" | "history beginning" | "history manual"
            | "history automatic" => {
                let Some(row) = selection.index.map(|i| &inventory.items[i]) else {
                    println!("No selection. Use / followed by a full ID.");
                    continue;
                };
                let id = text(row, "id");
                println!("Selected: {}", id.escape_debug());
                if row["unavailable"] == true || row["version"] != 2 {
                    println!("Inspection unavailable for this registration.");
                    continue;
                }
                let report = match command {
                    cmd if cmd.starts_with("history") => {
                        if super::super::history::plain(root, row, command).is_err() {
                            println!("Cannot inspect this snapshot. Refresh with r.");
                        }
                        continue;
                    }
                    "resources" | "storage" | "traffic" | "recovery" => {
                        let args = (command != "resources").then(|| format!("--{command}"));
                        let result = current(root, row).and_then(|cfg| {
                            let ws = root.join("workspaces").join(id);
                            crate::resource_view::report(&ws, &cfg, args.as_slice())
                        });
                        if result.is_err() {
                            println!("Cannot inspect this snapshot. Refresh with r.");
                        }
                        continue;
                    }
                    "plan" => super::plan(
                        root,
                        row,
                        "Cold open blocked. Type routes to review service routes.",
                    )
                    .map(|(body, _)| body),
                    "settings" => super::settings(root, row),
                    "routes" => access::review(root, row),
                    "audit" => access::audit(root, row),
                    "sealed" => access::sealed(root, row),
                    "transitions" => super::transitions(root, row),
                    "trials" => super::trials(root, row),
                    "groups" => super::groups(root, row),
                    "channels" => super::channels(root, row),
                    _ => observe(root, row).map(|(git, when)| {
                        format!("{git} · {}", when.as_deref().unwrap_or("time unavailable"))
                    }),
                };
                match report {
                    Ok(value) => display(&value),
                    Err(_) => println!("Cannot inspect this snapshot. Refresh with r."),
                }
                continue;
            }
            _ => {
                println!("Unknown command. This view cannot launch or change a workspace.");
                continue;
            }
        }
        list(&inventory, &selection);
    }
}
