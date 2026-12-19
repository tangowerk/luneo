//! A lane's questions (B-196 step 3): Claude Code's AskUserQuestion comes as a `can_use_tool`
//! request like a permission question; luneo shows each question with its options as buttons
//! (multi-select: toggles and Send), typed text (`@<lane> text`) answers the current one. When
//! every question has an answer, the request is allowed with `updatedInput` = the questions plus
//! `answers` (question text → the chosen label, labels joined with ", " for several, or the
//! user's own text). Deny refuses all of them.

use serde_json::{Map, Value as Json, json};

use crate::app::App;

#[derive(Clone, Debug)]
pub struct Question {
    pub question: String,
    pub header: String,
    /// (label, description).
    pub options: Vec<(String, String)>,
    pub multi: bool,
}

/// The questions of an AskUserQuestion input (empty if it has none).
pub fn parse(input: &Json) -> Vec<Question> {
    input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let question = q["question"].as_str()?.trim().to_string();
            let options = q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| Some((o["label"].as_str()?.to_string(), o["description"].as_str().unwrap_or("").to_string())))
                .collect();
            Some(Question { question, header: q["header"].as_str().unwrap_or("").to_string(), options, multi: q["multiSelect"] == true })
        })
        .collect()
}

/// The question to answer now: (its index, the question).
pub fn current(a: &super::Ask) -> Option<(usize, &Question)> {
    let i = a.answers.len();
    a.questions.get(i).map(|q| (i, q))
}

/// The option `opt` of the current question was clicked: a single choice answers it, a
/// multi-select one toggles the option (Send answers).
pub fn choose(app: &mut App, id: u64, opt: usize) -> Result<String, String> {
    let l = super::lane_mut(app, id).ok_or_else(|| format!("no lane {id}"))?;
    let a = l.ask.as_mut().ok_or("no open question")?;
    let (_, q) = current(a).ok_or("no open question")?;
    let (label, multi) = (q.options.get(opt).ok_or("no such option")?.0.clone(), q.multi);
    if multi {
        if let Some(p) = a.picked.iter().position(|&x| x == opt) {
            a.picked.remove(p);
        } else {
            a.picked.push(opt);
        }
        super::changed(app);
        return Ok(format!("{} {label}", if super::lane_mut(app, id).and_then(|l| l.ask.as_ref()).is_some_and(|a| a.picked.contains(&opt)) { "picked" } else { "unpicked" }));
    }
    a.answers.push(Json::String(label.clone()));
    finish(app, id).map(|e| e.unwrap_or_else(|| format!("answered: {label}")))
}

/// Send on a multi-select question: the picked options are its answer.
pub fn send(app: &mut App, id: u64) -> Result<String, String> {
    let l = super::lane_mut(app, id).ok_or_else(|| format!("no lane {id}"))?;
    let a = l.ask.as_mut().ok_or("no open question")?;
    let (_, q) = current(a).ok_or("no open question")?;
    if a.picked.is_empty() {
        return Err("pick at least one option".into());
    }
    let mut picked = a.picked.clone();
    picked.sort_unstable();
    let labels: Vec<String> = picked.iter().filter_map(|&i| q.options.get(i).map(|o| o.0.clone())).collect();
    a.answers.push(Json::String(labels.join(", ")));
    a.picked.clear();
    finish(app, id).map(|e| e.unwrap_or_else(|| format!("answered: {}", labels.join(", "))))
}

/// The user's own words answer the current question.
pub fn text(app: &mut App, id: u64, text: &str) -> Result<String, String> {
    let l = super::lane_mut(app, id).ok_or_else(|| format!("no lane {id}"))?;
    let a = l.ask.as_mut().ok_or("no open question")?;
    current(a).ok_or("no open question")?;
    a.answers.push(Json::String(text.trim().to_string()));
    a.picked.clear();
    finish(app, id).map(|e| e.unwrap_or_else(|| "answered".into()))
}

/// Every question answered: reply to Claude Code. Some(effect) when sent, None while more wait.
fn finish(app: &mut App, id: u64) -> Result<Option<String>, String> {
    let l = super::lane_mut(app, id).ok_or_else(|| format!("no lane {id}"))?;
    let name = l.name();
    let a = l.ask.as_ref().ok_or("no open question")?;
    if a.answers.len() < a.questions.len() {
        super::changed(app);
        return Ok(None);
    }
    let mut answers = Map::new();
    for (q, v) in a.questions.iter().zip(&a.answers) {
        answers.insert(q.question.clone(), v.clone());
    }
    let mut input = a.input.clone();
    input["answers"] = Json::Object(answers);
    let rid = a.request_id.clone();
    let summary: Vec<String> = a.answers.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
    l.ask = None;
    super::control_reply(l, &rid, json!({ "behavior": "allow", "updatedInput": input }));
    l.phase = super::Phase::Working;
    l.since = super::now_ms();
    app.core.items.remove(&super::item_id(id));
    super::changed(app);
    Ok(Some(format!("answered {name}: {}", summary.join(" · "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_questions() {
        let input = json!({ "questions": [
            { "question": "Which format?", "header": "Format", "multiSelect": false,
              "options": [{ "label": "Summary", "description": "Brief" }, { "label": "Detailed", "description": "Full" }] },
            { "question": "Which parts?", "header": "Parts", "multiSelect": true,
              "options": [{ "label": "Intro", "description": "" }, { "label": "End", "description": "" }] },
        ]});
        let q = parse(&input);
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].options[1].0, "Detailed");
        assert!(!q[0].multi && q[1].multi);
        assert!(parse(&json!({ "command": "ls" })).is_empty());
    }
}
