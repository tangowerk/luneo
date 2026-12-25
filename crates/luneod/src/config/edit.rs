//! Changing luneo.toml without touching the rest of it: comments, order and spelling stay.

use super::*;

/// Sets (`Some`) or removes (`None`) the dotted `key` in `text`, keeping everything else.
/// Returns the new text and the value the file had before (None: key was absent). The tests' short form of [`edit_slot`].
#[cfg(test)]
pub fn edit(text: &str, key: &str, value: Option<&Json>) -> Result<(String, Option<Json>), String> {
    edit_slot(text, key, value, None).map(|e| (e.text, e.old))
}

/// The result of [`edit_slot`].
pub struct Edited {
    pub text: String,
    /// The value the file had before (None: key was absent).
    pub old: Option<Json>,
    /// Where and how the old value was written (position, comments, spelling, the tables its
    /// removal pruned): handed back to `edit_slot` with `old`, it puts the file back byte for
    /// byte. None when the key was absent (removing the new key is exact already).
    pub slot: Option<Json>,
}

/// [`edit`] that also returns the old entry's slot, and takes one: a `slot` from an earlier edit
/// of the same key restores that entry exactly (where it was, with its comments) as long as
/// it still holds `value` and its place is free; otherwise the edit is a plain one.
pub fn edit_slot(text: &str, key: &str, value: Option<&Json>, slot: Option<&Json>) -> Result<Edited, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("invalid key {key:?}"));
    }
    if let (Some(v), Some(slot)) = (value, slot) {
        let old = item_at(doc.as_item(), &parts).and_then(item_json);
        let redo = make_slot(doc.as_item(), &parts, false);
        let mut restored = doc.clone();
        if restore_slot(&mut restored, &parts, v, slot).is_some() {
            // Read back what would be written: the key holds the value and the rest of the file
            // says what it said before (else a plain edit).
            let text = restored.to_string();
            if restored_ok(&doc, &text, &parts, v) {
                return Ok(Edited { text, slot: old.as_ref().and(redo), old });
            }
        }
    }
    let new_slot = make_slot(doc.as_item(), &parts, value.is_none());
    let (last, parents) = parts.split_last().expect("non-empty");
    let mut item: &mut Item = doc.as_item_mut();
    for p in parents {
        if value.is_none() && item.get(p).is_none() {
            return Ok(Edited { text: text.to_string(), old: None, slot: None }); // nothing to remove
        }
        if item.get(p).is_none() {
            item.as_table_like_mut()
                .ok_or_else(|| format!("{key}: {p} is not a table"))?
                .insert(p, Item::Table({
                    // Implicit: a table holding only subtables gets no header of its own.
                    let mut t = toml_edit::Table::new();
                    t.set_implicit(true);
                    t
                }));
        }
        item = item.get_mut(p).expect("just ensured");
        if !item.is_table_like() {
            return Err(format!("{key}: {p} is not a table"));
        }
    }
    let table = item.as_table_like_mut().expect("checked");
    // Tables too (`[ai.providers.x]`): their undo must bring the whole table back.
    let old = table.get(last).and_then(item_json);
    match value {
        Some(v) => {
            let mut new = from_json(v)?;
            // Keep the spacing and trailing comment of the value being replaced.
            if let Some(old) = table.get(last).and_then(|i| i.as_value()) {
                *new.decor_mut() = old.decor().clone();
            }
            table.insert(last, Item::Value(new));
        }
        None => {
            table.remove(last);
            // Drop the tables the removal left empty, deepest first.
            for depth in (1..=parents.len()).rev() {
                let (name, path) = parents[..depth].split_last().expect("depth >= 1");
                let mut it: &mut Item = doc.as_item_mut();
                for p in path {
                    it = it.get_mut(p).expect("walked before");
                }
                let tl = it.as_table_like_mut().expect("walked before");
                if tl.get(name).and_then(|i| i.as_table_like()).is_some_and(|t| t.is_empty()) {
                    tl.remove(name);
                }
            }
        }
    }
    let slot = if old.is_some() { new_slot } else { None };
    Ok(Edited { text: doc.to_string(), old, slot })
}

/// A restored text parses, holds `value` at `parts`, and apart from that key says what `before`
/// said (compared as data: the slot may only change formatting and place).
pub(super) fn restored_ok(before: &DocumentMut, text: &str, parts: &[&str], value: &Json) -> bool {
    let Ok(after) = text.parse::<DocumentMut>() else { return false };
    if item_at(after.as_item(), parts).and_then(item_json).as_ref() != Some(value) {
        return false;
    }
    let strip = |doc: &DocumentMut| {
        let mut j = item_json(doc.as_item()).unwrap_or(Json::Null);
        remove_json(&mut j, parts);
        j
    };
    strip(before) == strip(&after)
}

/// Removes the dotted path from a JSON tree and the objects that removal leaves empty.
pub(super) fn remove_json(j: &mut Json, parts: &[&str]) {
    let Some((first, rest)) = parts.split_first() else { return };
    let Some(map) = j.as_object_mut() else { return };
    if rest.is_empty() {
        map.remove(*first);
        return;
    }
    if let Some(child) = map.get_mut(*first) {
        remove_json(child, rest);
        if child.as_object().is_some_and(|m| m.is_empty()) {
            map.remove(*first);
        }
    }
}

pub(super) fn item_at<'a>(mut item: &'a Item, path: &[&str]) -> Option<&'a Item> {
    for p in path {
        item = item.as_table_like()?.get(p)?;
    }
    Some(item)
}

pub(super) fn item_at_mut<'a>(mut item: &'a mut Item, path: &[&str]) -> Option<&'a mut Item> {
    for p in path {
        item = item.as_table_like_mut()?.get_mut(p)?;
    }
    Some(item)
}

/// The slot of the entry at `parts`: the outermost entry an edit replaces or (`removing`)
/// takes away together with the tables it leaves empty, as TOML text with its comments, its
/// index among its parent's entries and the document positions of its tables.
pub(super) fn make_slot(root: &Item, parts: &[&str], removing: bool) -> Option<Json> {
    item_at(root, parts)?;
    let mut depth = parts.len();
    // A removal also prunes each parent it leaves empty, deepest first.
    while removing && depth > 1 && item_at(root, &parts[..depth - 1])?.as_table_like()?.len() == 1 {
        depth -= 1;
    }
    let (name, parent_path) = parts[..depth].split_last()?;
    let parent = item_at(root, parent_path)?.as_table_like()?;
    let index = parent.iter().position(|(k, _)| k == *name)?;
    let (k, item) = parent.get_key_value(name)?;
    let mut frag = DocumentMut::new();
    frag.as_table_mut().insert_formatted(k, item.clone());
    // Each header of the entry with the number of other headers shown before it (positions
    // are renumbered when the file is read again, so they can't be kept as they are).
    let base: Vec<String> = parts[..depth].iter().map(|p| p.to_string()).collect();
    let mut own = Vec::new();
    table_paths(item, &mut Vec::new(), &mut own);
    let order = table_order(root);
    let positions: Vec<Json> = own
        .iter()
        .filter_map(|rel| {
            let abs = [base.clone(), rel.clone()].concat();
            let at = order.iter().position(|p| *p == abs)?;
            let before = order[..at].iter().filter(|p| !p.starts_with(&base)).count();
            Some(serde_json::json!([rel, before]))
        })
        .collect();
    Some(serde_json::json!({
        "path": parts[..depth],
        "index": index,
        "toml": frag.to_string(),
        "positions": positions,
    }))
}

/// The paths (keys; an array of tables adds the entry's index) of the header tables in `item`,
/// `item` itself included.
pub(super) fn table_paths(item: &Item, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    let table = |t: &toml_edit::Table, path: &mut Vec<String>, out: &mut Vec<Vec<String>>| {
        if !t.is_dotted() {
            out.push(path.clone());
        }
        for (k, v) in t.iter() {
            path.push(k.to_string());
            table_paths(v, path, out);
            path.pop();
        }
    };
    match item {
        Item::Table(t) => table(t, path, out),
        Item::ArrayOfTables(a) => {
            for (i, t) in a.iter().enumerate() {
                path.push(i.to_string());
                table(t, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

/// The header tables of a document in the order they are written (as toml_edit's Display
/// orders them: by position, a table without one right after the one before it).
pub(super) fn table_order(root: &Item) -> Vec<Vec<String>> {
    let mut paths = Vec::new();
    table_paths(root, &mut Vec::new(), &mut paths);
    let mut last = 0;
    let mut keyed: Vec<(isize, Vec<String>)> = paths
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            if let Some(pos) = table_at(root, &p).and_then(toml_edit::Table::position) {
                last = pos;
            }
            (last, p)
        })
        .collect();
    keyed.sort_by_key(|(pos, _)| *pos);
    keyed.into_iter().map(|(_, p)| p).collect()
}

pub(super) fn table_at<'a>(item: &'a Item, path: &[String]) -> Option<&'a toml_edit::Table> {
    let Some((p, rest)) = path.split_first() else { return item.as_table() };
    match item {
        Item::ArrayOfTables(a) => {
            let t = a.get(p.parse().ok()?)?;
            let Some((q, rest)) = rest.split_first() else { return Some(t) };
            table_at(t.get(q)?, rest)
        }
        other => table_at(other.as_table_like()?.get(p)?, rest),
    }
}

pub(super) fn table_at_mut<'a>(item: &'a mut Item, path: &[String]) -> Option<&'a mut toml_edit::Table> {
    let Some((p, rest)) = path.split_first() else { return item.as_table_mut() };
    match item {
        Item::ArrayOfTables(a) => {
            let t = a.get_mut(p.parse().ok()?)?;
            let Some((q, rest)) = rest.split_first() else { return Some(t) };
            table_at_mut(t.get_mut(q)?, rest)
        }
        other => table_at_mut(other.as_table_like_mut()?.get_mut(p)?, rest),
    }
}

/// Puts a slot's entry back when it still holds `value` at `parts` and its place is free (or,
/// for the key itself, holds a value to replace). None: the slot doesn't fit, nothing changed.
pub(super) fn restore_slot(doc: &mut DocumentMut, parts: &[&str], value: &Json, slot: &Json) -> Option<()> {
    let path: Vec<&str> = slot.get("path")?.as_array()?.iter().map(|p| p.as_str()).collect::<Option<_>>()?;
    if path.is_empty() || path.len() > parts.len() || path != parts[..path.len()] {
        return None;
    }
    let frag: DocumentMut = slot.get("toml")?.as_str()?.parse().ok()?;
    let (name, parent_path) = path.split_last()?;
    let (key, item) = frag.as_table().get_key_value(name)?;
    let (key, item) = (key.clone(), item.clone());
    // The entry must hold the value and nothing else (the pruned tables only the way to it): a
    // slot changes where and how the value is written, never what the file says.
    let want = parts[path.len()..].iter().rev().fold(value.clone(), |v, k| serde_json::json!({ *k: v }));
    if item_json(&item).as_ref() != Some(&want) {
        return None;
    }
    let mut own: Vec<(Vec<String>, usize)> = Vec::new();
    for p in slot.get("positions")?.as_array()? {
        own.push((serde_json::from_value(p.get(0)?.clone()).ok()?, p.get(1)?.as_u64()? as usize));
    }
    let base: Vec<String> = path.iter().map(|p| p.to_string()).collect();
    let mut order: Vec<Vec<String>> = table_order(doc.as_item()).into_iter().filter(|p| !p.starts_with(&base)).collect();
    let parent = item_at_mut(doc.as_item_mut(), parent_path)?;
    let existing = parent.as_table_like()?.contains_key(name).then_some(());
    if existing.is_some() && path.len() != parts.len() {
        return None; // a pruned table is back (keys added under it): a plain edit
    }
    let index = slot.get("index")?.as_u64()? as usize;
    match parent {
        Item::Table(t) => {
            // In place when it is there, else at the end and the later ones moved after it.
            let later: Vec<String> =
                if existing.is_some() { Vec::new() } else { t.iter().skip(index).map(|(k, _)| k.to_string()).collect() };
            t.insert_formatted(&key, item);
            for k in later {
                let (k, v) = t.remove_entry(&k)?;
                t.insert_formatted(&k, v);
            }
        }
        Item::Value(toml_edit::Value::InlineTable(t)) => {
            let v = item.into_value().ok()?;
            let later: Vec<String> =
                if existing.is_some() { Vec::new() } else { t.iter().skip(index).map(|(k, _)| k.to_string()).collect() };
            t.insert_formatted(&key, v);
            for k in later {
                let (k, v) = t.remove_entry(&k)?;
                t.insert_formatted(&k, v);
            }
        }
        _ => return None,
    }
    // Number the headers again with the entry's ones where they were.
    own.sort_by_key(|(_, before)| *before);
    for (n, (rel, before)) in own.into_iter().enumerate() {
        order.insert((before + n).min(order.len()), [base.clone(), rel].concat());
    }
    for (i, p) in order.iter().enumerate() {
        if let Some(t) = table_at_mut(doc.as_item_mut(), p) {
            t.set_position(Some(i as isize + 1));
        }
    }
    Some(())
}

/// Replaces or removes entries of the top-level array of tables `[[<list>]]` matched by `field`
/// (autostart/cmd): Some(table) replaces the entry in place (or appends it, `field` first), None
/// removes it. Returns the new text and the old entries.
pub fn set_keyed(text: &str, list: &str, field: &str, changes: &[(String, Option<Json>)]) -> Result<(String, Vec<Option<Json>>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let top = doc.as_table_mut();
    if top.get(list).is_none() {
        top.insert(list, Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    let arr = top.get_mut(list).and_then(Item::as_array_of_tables_mut).ok_or_else(|| format!("{list} is not an array of tables"))?;
    let mut olds = Vec::new();
    for (key, entry) in changes {
        let pos = arr.iter().position(|t| t.get(field).and_then(Item::as_str) == Some(key.as_str()));
        olds.push(pos.and_then(|i| arr.get(i)).map(|t| {
            Json::Object(t.iter().filter_map(|(k, v)| Some((k.to_string(), item_json(v)?))).collect())
        }));
        let new = match entry {
            Some(Json::Object(m)) => {
                let mut t = toml_edit::Table::new();
                t.insert(field, Item::Value(key.as_str().into()));
                // Conditions right after the key, then the rest.
                if let Some(v) = m.get("match").filter(|v| !v.is_null()) {
                    t.insert("match", Item::Value(from_json(v)?));
                }
                for (k, v) in m.iter().filter(|(k, v)| k.as_str() != field && k.as_str() != "match" && !v.is_null()) {
                    t.insert(k, Item::Value(from_json(v)?));
                }
                Some(t)
            }
            Some(_) => return Err(format!("{list} entry {key} must be a table")),
            None => None,
        };
        match (pos, new) {
            (Some(i), Some(t)) => {
                let old = arr.get_mut(i).expect("position");
                let decor = old.decor().clone();
                *old = t;
                *old.decor_mut() = decor;
            }
            (Some(i), None) => {
                arr.remove(i);
            }
            (None, Some(t)) => arr.push(t),
            (None, None) => {}
        }
    }
    if arr.is_empty() {
        top.remove(list);
    }
    Ok((doc.to_string(), olds))
}

/// Sets (None: removes) the flicker filter of the `[[beam]]` called `name`. Returns the new text and what the entry had.
pub fn set_flicker_filter(text: &str, name: &str, value: Option<luneo_wmconf::Flicker>) -> Result<(String, Option<Json>), String> {
    const KEY: &str = "flicker_filter";
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let beams = doc.get_mut("beam").and_then(Item::as_array_of_tables_mut);
    let beam = beams.and_then(|b| b.iter_mut().find(|b| b.get("name").and_then(Item::as_str) == Some(name)));
    let beam = beam.ok_or_else(|| format!("no [[beam]] called {name:?}"))?;
    let old = beam.get(KEY).and_then(item_json);
    match value {
        Some(v) => {
            beam[KEY] = Item::Value(from_json(&serde_json::json!(v))?);
        }
        None => drop(beam.remove(KEY)),
    }
    Ok((doc.to_string(), old))
}

/// Replaces the user's `[[bind]]` entries on each key combination (compared normalised, so
/// "super + w" is "SUPER + W"): Some(list) writes those entries where the first old one was (or at
/// the end), None removes them. Entries on the same keys still in `[[hypr.bind]]` (a config the
/// pre-w9 migration hasn't moved) are removed too and count as old entries when `[[bind]]` had
/// none. Returns the new text and the old entries of each change.
/// Entries per key combination (None: none of the user's).
pub type BindEntries = Option<Vec<Json>>;

pub fn set_binds(text: &str, changes: &[(String, BindEntries)]) -> Result<(String, Vec<BindEntries>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let tables_of = |i: Option<&Item>, name: &str| -> Result<Vec<toml_edit::Table>, String> {
        match i {
            None => Ok(Vec::new()),
            Some(i) => Ok(i.as_array_of_tables().ok_or(format!("{name} is not an array of tables"))?.iter().cloned().collect()),
        }
    };
    let mut tables = tables_of(doc.get("bind"), "bind")?;
    let mut legacy = tables_of(doc.get("hypr").and_then(|h| h.get("bind")), "hypr.bind")?;
    let legacy_len = legacy.len();
    let norm = |t: &toml_edit::Table| t.get("keys").and_then(Item::as_str).map(crate::binds::norm_keys);
    // Old entries without their keys: they are keys.bind entries again (its undo).
    let as_json = |t: &toml_edit::Table| {
        Json::Object(t.iter().filter(|(k, _)| *k != "keys").filter_map(|(k, v)| Some((k.to_string(), to_json(v.as_value()?)))).collect())
    };
    let mut olds = Vec::new();
    for (keys, entries) in changes {
        let want = crate::binds::norm_keys(keys);
        if want.is_empty() {
            return Err("keys is empty".into());
        }
        let hits = |ts: &[toml_edit::Table]| -> Vec<usize> { (0..ts.len()).filter(|&i| norm(&ts[i]).as_deref() == Some(want.as_str())).collect() };
        let hit = hits(&tables);
        let old_hit = hits(&legacy);
        let old: Vec<Json> = if hit.is_empty() { old_hit.iter().map(|&i| as_json(&legacy[i])).collect() } else { hit.iter().map(|&i| as_json(&tables[i])).collect() };
        olds.push((!old.is_empty()).then_some(old));
        for &i in old_hit.iter().rev() {
            legacy.remove(i);
        }
        let at = hit.first().copied().unwrap_or(tables.len());
        for &i in hit.iter().rev() {
            tables.remove(i);
        }
        let mut new = Vec::new();
        for e in entries.iter().flatten() {
            let Json::Object(m) = e else { return Err(format!("bind on {keys} must be a table")) };
            let mut t = toml_edit::Table::new();
            t.insert("keys", Item::Value(keys.as_str().into()));
            let order = ["desc", "luneo", "exec", "dsp", "args"];
            for k in order {
                if let Some(v) = m.get(k).filter(|v| !v.is_null()) {
                    t.insert(k, Item::Value(from_json(v)?));
                }
            }
            for (k, v) in m.iter().filter(|(k, v)| k.as_str() != "keys" && !order.contains(&k.as_str()) && !v.is_null()) {
                t.insert(k, Item::Value(from_json(v)?));
            }
            new.push(t);
        }
        for (j, t) in new.into_iter().enumerate() {
            tables.insert(at + j, t);
        }
    }
    let arr = |ts: Vec<toml_edit::Table>| {
        let mut arr = toml_edit::ArrayOfTables::new();
        for t in ts {
            arr.push(t);
        }
        Item::ArrayOfTables(arr)
    };
    if legacy.len() != legacy_len
        && let Some(hypr) = doc.get_mut("hypr").and_then(Item::as_table_like_mut)
    {
        if legacy.is_empty() {
            hypr.remove("bind");
        } else {
            hypr.insert("bind", arr(legacy));
        }
        if hypr.is_empty() {
            doc.as_table_mut().remove("hypr");
        }
    }
    if tables.is_empty() {
        doc.as_table_mut().remove("bind");
    } else {
        // New tables go after every existing one (an array of tables split over the file would
        // otherwise take them in between).
        let mut pos = last_position(doc.as_table()) + 1;
        let had = doc.get("bind").is_some();
        let mut tables = tables;
        if !had {
            for t in &mut tables {
                t.set_position(Some(pos));
                pos += 1;
            }
        }
        doc.as_table_mut().insert("bind", arr(tables));
    }
    Ok((doc.to_string(), olds))
}

/// Adds (`mute`) or removes a plain mute rule `[[notify.rule]] app = "<app>" mute = true`.
/// Returns the new text (unchanged if there was nothing to do).
pub fn set_mute_rule(text: &str, app: &str, mute: bool) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let is_plain = |t: &toml_edit::Table| {
        t.get("app").and_then(|v| v.as_str()) == Some(app)
            && t.get("mute").and_then(|v| v.as_bool()) == Some(true)
            && t.iter().all(|(k, _)| k == "app" || k == "mute")
    };
    let notify = doc.entry("notify").or_insert(Item::Table(toml_edit::Table::new()));
    let notify = notify.as_table_like_mut().ok_or("notify is not a table")?;
    if notify.get("rule").is_none() {
        if !mute {
            return Ok(text.to_string());
        }
        notify.insert("rule", Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    let rules = notify.get_mut("rule").and_then(|i| i.as_array_of_tables_mut()).ok_or("notify.rule is not [[notify.rule]]")?;
    let exists = rules.iter().any(is_plain);
    if mute && !exists {
        let mut t = toml_edit::Table::new();
        t.insert("app", toml_edit::value(app));
        t.insert("mute", toml_edit::value(true));
        rules.push(t);
    } else if !mute && exists {
        rules.retain(|t| !is_plain(t));
    } else {
        return Ok(text.to_string());
    }
    Ok(doc.to_string())
}

pub(crate) fn from_json(v: &Json) -> Result<toml_edit::Value, String> {
    Ok(match v {
        Json::Bool(b) => (*b).into(),
        Json::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().ok_or("number out of range")?.into(),
        },
        Json::String(s) => s.as_str().into(),
        Json::Array(a) => {
            let mut arr = toml_edit::Array::new();
            for x in a {
                arr.push(from_json(x)?);
            }
            toml_edit::Value::Array(arr)
        }
        Json::Object(m) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, x) in m {
                t.insert(k, from_json(x)?);
            }
            toml_edit::Value::InlineTable(t)
        }
        Json::Null => return Err("value must be a bool, number, string, array or table".into()),
    })
}

/// Any item as JSON: values, tables (also `[a.b]` sections and their subtables) and arrays of tables.
pub(crate) fn item_json(i: &Item) -> Option<Json> {
    match i {
        Item::None => None,
        Item::Value(v) => Some(to_json(v)),
        Item::Table(t) => Some(Json::Object(t.iter().filter_map(|(k, v)| Some((k.to_string(), item_json(v)?))).collect())),
        Item::ArrayOfTables(a) => Some(Json::Array(
            a.iter().map(|t| Json::Object(t.iter().filter_map(|(k, v)| Some((k.to_string(), item_json(v)?))).collect())).collect(),
        )),
    }
}

pub(super) fn to_json(v: &toml_edit::Value) -> Json {
    match v {
        toml_edit::Value::Boolean(b) => Json::Bool(*b.value()),
        toml_edit::Value::Integer(i) => Json::from(*i.value()),
        toml_edit::Value::Float(f) => Json::from(*f.value()),
        toml_edit::Value::String(s) => Json::String(s.value().clone()),
        toml_edit::Value::Array(a) => Json::Array(a.iter().map(to_json).collect()),
        toml_edit::Value::InlineTable(t) => Json::Object(t.iter().map(|(k, v)| (k.to_string(), to_json(v))).collect()),
        other => Json::String(other.to_string().trim().to_string()),
    }
}

/// The highest document position of any table in `t` (-1: none).
pub(crate) fn last_position(t: &toml_edit::Table) -> isize {
    let mut max = t.position().unwrap_or(-1);
    for (_, it) in t.iter() {
        match it {
            toml_edit::Item::Table(s) => max = max.max(last_position(s)),
            toml_edit::Item::ArrayOfTables(a) => {
                for s in a.iter() {
                    max = max.max(last_position(s));
                }
            }
            _ => {}
        }
    }
    max
}
