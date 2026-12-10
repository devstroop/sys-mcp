use crate::gui::GuiClient;
use crate::mcp::handlers::{json_pretty, str_arg, u64_arg};
use crate::protocol::mcp::ToolResult;
use serde_json::Value;

pub(crate) async fn handle_list_windows(client: &GuiClient) -> Result<ToolResult, String> {
    let windows = client.list_windows().await.map_err(|e| e.to_string())?;
    Ok(ToolResult::text(json_pretty(&windows)?))
}

pub(crate) async fn handle_get_active_window(client: &GuiClient) -> Result<ToolResult, String> {
    let window = client
        .get_active_window()
        .await
        .map_err(|e| e.to_string())?;
    Ok(ToolResult::text(json_pretty(&window)?))
}

pub(crate) async fn handle_focus_window(
    client: &GuiClient,
    args: &Value,
) -> Result<ToolResult, String> {
    if let Some(id) = args.get("window_id").and_then(Value::as_u64) {
        client.focus_window(id).await.map_err(|e| e.to_string())?;
        Ok(ToolResult::text(format!("Focused window {id}.")))
    } else if let Some(title) = args.get("title").and_then(Value::as_str) {
        let matches = client
            .find_windows_by_title(title)
            .await
            .map_err(|e| e.to_string())?;
        if matches.is_empty() {
            Err(format!("No window found matching '{title}'."))
        } else {
            let id = matches[0].id;
            client.focus_window(id).await.map_err(|e| e.to_string())?;
            Ok(ToolResult::text(format!(
                "Focused window '{}' (id: {id}).",
                matches[0].title
            )))
        }
    } else {
        Err("Provide window_id or title.".to_string())
    }
}

pub(crate) async fn handle_move_resize_window(
    client: &GuiClient,
    args: &Value,
) -> Result<ToolResult, String> {
    let wid = u64_arg(args, "window_id")?;
    let x_arg = args.get("x").and_then(Value::as_i64);
    let y_arg = args.get("y").and_then(Value::as_i64);
    let w_arg = args.get("width").and_then(Value::as_u64);
    let h_arg = args.get("height").and_then(Value::as_u64);

    if x_arg.is_some() || y_arg.is_some() {
        let (x, y) = match (x_arg, y_arg) {
            (Some(x), Some(y)) => (x, y),
            _ => {
                let windows = client.list_windows().await.map_err(|e| e.to_string())?;
                let win = windows
                    .iter()
                    .find(|w| w.id == wid)
                    .ok_or_else(|| format!("Window {wid} not found"))?;
                (x_arg.unwrap_or(win.x as i64), y_arg.unwrap_or(win.y as i64))
            }
        };
        let x = i32::try_from(x).map_err(|_| "invalid argument: x out of i32 range".to_string())?;
        let y = i32::try_from(y).map_err(|_| "invalid argument: y out of i32 range".to_string())?;
        client
            .move_window(wid, x, y)
            .await
            .map_err(|e| e.to_string())?;
    }

    if w_arg.is_some() || h_arg.is_some() {
        let (w, h) = match (w_arg, h_arg) {
            (Some(w), Some(h)) => (w, h),
            _ => {
                let windows = client.list_windows().await.map_err(|e| e.to_string())?;
                let win = windows
                    .iter()
                    .find(|w| w.id == wid)
                    .ok_or_else(|| format!("Window {wid} not found"))?;
                (
                    w_arg.unwrap_or(win.width as u64),
                    h_arg.unwrap_or(win.height as u64),
                )
            }
        };
        let w =
            u32::try_from(w).map_err(|_| "invalid argument: width out of u32 range".to_string())?;
        let h = u32::try_from(h)
            .map_err(|_| "invalid argument: height out of u32 range".to_string())?;
        client
            .resize_window(wid, w, h)
            .await
            .map_err(|e| e.to_string())?;
    }

    Ok(ToolResult::text("Window updated."))
}

pub(crate) async fn handle_window_action(
    client: &GuiClient,
    args: &Value,
) -> Result<ToolResult, String> {
    let wid = u64_arg(args, "window_id")?;
    let action = str_arg(args, "action")?;

    match action {
        "minimize" => client
            .minimize_window(wid)
            .await
            .map_err(|e| e.to_string())?,
        "maximize" => client
            .maximize_window(wid)
            .await
            .map_err(|e| e.to_string())?,
        "restore" => client
            .restore_window(wid)
            .await
            .map_err(|e| e.to_string())?,
        "close" => client.close_window(wid).await.map_err(|e| e.to_string())?,
        _ => return Err(format!("unknown action: {action}")),
    }

    Ok(ToolResult::text(format!("{action} done.")))
}

pub(crate) async fn handle_find_windows(
    client: &GuiClient,
    args: &Value,
) -> Result<ToolResult, String> {
    let query = str_arg(args, "query")?;
    let windows = client
        .find_windows_by_title(query)
        .await
        .map_err(|e| e.to_string())?;
    if windows.is_empty() {
        Ok(ToolResult::text(format!("No windows matching '{query}'.")))
    } else {
        Ok(ToolResult::text(json_pretty(&windows)?))
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Accessibility handlers
// ═══════════════════════════════════════════════════════════════════════════
