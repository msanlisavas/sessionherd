//! `sherd mcp`: the deputy's only tools, as an MCP server on standard input and output.
use crate::deputy;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{BufRead, Write},
    sync::Mutex,
};

/// Ids of calls the client gave up on.
static CANCELLED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn cancel(id: &Value) {
    if let Ok(mut set) = CANCELLED.lock() {
        set.get_or_insert_with(HashSet::new).insert(id.to_string());
    }
}

fn cancelled(id: &Value) -> bool {
    CANCELLED.lock().is_ok_and(|set| set.as_ref().is_some_and(|s| s.contains(&id.to_string())))
}

pub fn serve() {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if request["method"] == "notifications/cancelled" {
            cancel(&request["params"]["requestId"]);
        }
        // Notifications have no id and get no answer.
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        // Calls run side by side: `next` may wait for hours.
        let ticket = if request["params"]["name"] == "next" { deputy::ticket() } else { 0 };
        std::thread::spawn(move || {
            let mut response = json!({"jsonrpc": "2.0", "id": id});
            match handle(&request, ticket) {
                Some(result) => response["result"] = result,
                None => response["error"] = json!({"code": -32601, "message": "Method not found"}),
            }
            if cancelled(&response["id"]) {
                return;
            }
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{response}");
            let _ = out.flush();
        });
    }
}

fn handle(request: &Value, ticket: u64) -> Option<Value> {
    let params = &request["params"];
    Some(match request["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "sherd", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            call(params["name"].as_str().unwrap_or_default(), &params["arguments"], &request["id"], ticket)
        }
        _ => return None,
    })
}

fn call(tool: &str, args: &Value, id: &Value, ticket: u64) -> Value {
    let text = |key: &str| args[key].as_str().unwrap_or_default();
    let result = match tool {
        "next" => {
            Ok(serde_json::to_string_pretty(&deputy::next(ticket, || cancelled(id))).unwrap_or_default())
        }
        "answer" => serde_json::from_value(args.clone()).map_err(|e| e.to_string()).and_then(deputy::answer),
        "hold" => deputy::hold(text("id"), text("reason")),
        "skip" => deputy::skip(text("id")),
        _ => Err(format!("Unknown tool: {tool}")),
    };
    let (text, failed) = match result {
        Ok(text) => (text, false),
        Err(text) => (text, true),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": failed})
}

fn tools() -> Value {
    let id = json!({"type": "string", "description": "The item's id"});
    let reason = json!({"type": "string", "description": "One line for the person to read later"});
    json!([
        {
            "name": "next",
            "description": "Wait until a session needs something and return it. Can take hours.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "answer",
            "description": "Answer for the person. Fill the one field that fits the item's kind.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": id,
                    "text": {"type": "string", "description": "kind stopped: the message to send to the session"},
                    "answers": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "kind question: each question's exact text mapped to the chosen option's label, or to free text",
                    },
                    "allow": {"type": "boolean", "description": "kind permission or plan"},
                    "reason": reason,
                },
                "required": ["id", "reason"],
            },
        },
        {
            "name": "hold",
            "description": "Leave the item for the person.",
            "inputSchema": {"type": "object", "properties": {"id": id, "reason": reason}, "required": ["id", "reason"]},
        },
        {
            "name": "skip",
            "description": "kind stopped only: the session finished and asks for nothing.",
            "inputSchema": {"type": "object", "properties": {"id": id}, "required": ["id"]},
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_enough_mcp() {
        let r = handle(&json!({"method": "initialize", "params": {"protocolVersion": "x"}}), 0).unwrap();
        assert_eq!(r["protocolVersion"], "x");
        let list = handle(&json!({"method": "tools/list"}), 0).unwrap();
        let names: Vec<_> =
            list["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["next", "answer", "hold", "skip"]);
        assert!(handle(&json!({"method": "resources/list"}), 0).is_none());
        let bad = call("skip", &json!({"id": "../../x"}), &json!(1), 0);
        assert_eq!(bad["isError"], true);
    }
}
