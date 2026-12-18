//! Read the droid's account snapshot through the local daemon only.
use super::{Client, Home, INSTANCE, Need, Out, Value, json};
use crate::exit::Failure;
use std::time::SystemTime;

pub(super) async fn run(home: &Home, out: Out) -> Result<(), Failure> {
    let client = Client::connect(home, true, Need::Nothing).await?;
    let params = json!({
        "target": format!("{INSTANCE}/{}", portos_agent::plugin::ROUTE_ID),
        "message": "assistant-session/usage",
    });
    let result = client.call("message/dispatch", params).await;
    client.close().await;
    let usage = result?["response"]["body"].take();
    if !usage.is_object() {
        return Err(portos_agent::codex::usage::unavailable().into());
    }
    if out.json {
        out.value(&usage);
    } else {
        print_usage(&usage);
    }
    Ok(())
}

fn print_usage(usage: &Value) {
    println!("Plan usage");
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    for (key, label) in [("primary", "Primary"), ("secondary", "Secondary")] {
        let window = &usage[key];
        let Some(used) = window["usedPercent"].as_u64() else { continue };
        let duration = window["windowDurationMins"].as_u64().map_or_else(String::new, |n| format!(" ({n} min)"));
        let reset = window["resetsAt"].as_u64().map_or_else(String::new, |at| {
            let minutes = at.saturating_sub(now).div_ceil(60);
            format!(" · Resets in {} h {} min", minutes / 60, minutes % 60)
        });
        println!("{label}{duration}  {used}% used{reset}");
    }
    let credits = &usage["credits"];
    let balance = if credits["unlimited"] == true {
        "Unlimited".to_owned()
    } else {
        credits["balance"].as_f64().map_or_else(|| "Not reported".to_owned(), |b| format!("{b:.2}"))
    };
    println!("Credits  {balance}");
    let depleted =
        matches!(usage["rateLimitReachedType"].as_str(), Some("workspace_owner_credits_depleted" | "workspace_member_credits_depleted"));
    if (credits["hasCredits"] == false || depleted) && credits["unlimited"] != true {
        println!("Credits are exhausted.");
    }
    if credits["overageLimitReached"] == true {
        println!("Overage limit reached.");
    }
    if usage["spendControlReached"] == true {
        println!("Spend control reached.");
    }
    if usage["limitReached"] == true {
        println!("You've reached your limit.");
    }
}
