//! Isolated cross-language wire probe; no credentials or product files loaded.
use futures::StreamExt;
use jz_plugin_common::pair_a2a::{client, protocol::*};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = std::env::args().nth(1).ok_or("missing fixture endpoint")?;
    if endpoint == "--authenticated-fixture" {
        return authenticated_fixture().await;
    }
    let cli = client(&endpoint, "synthetic-interop-only")?;
    let request = SendMessageRequest {
        message: Message::new(
            Role::User,
            vec![Part::text("synthetic interoperability check")],
        ),
        configuration: None,
        metadata: None,
        tenant: None,
    };
    let mut stream = cli.send_streaming_message(&request).await?;
    let mut id = None;
    while let Some(event) = stream.next().await {
        let event = event?;
        println!("{}", serde_json::to_string(&event)?);
        // The SDK serialization is the protocol authority; this probe only
        // extracts the assigned ID to verify retrieval with a fresh client.
        let json = serde_json::to_value(&event)?;
        if let Some(value) = json.pointer("/task/id").and_then(serde_json::Value::as_str) {
            id = Some(value.to_owned());
        }
    }
    let recovered = client(&endpoint, "synthetic-interop-only")?
        .get_task(&GetTaskRequest {
            id: id.ok_or("missing assigned task ID")?,
            history_length: None,
            tenant: None,
        })
        .await?;
    if recovered.status.state != TaskState::Completed {
        return Err("result not recoverable".into());
    }
    println!("PAIR_A2A_RUST_INTEROP_PASS");
    Ok(())
}

async fn authenticated_fixture() -> Result<(), Box<dyn std::error::Error>> {
    use jz_plugin_common::pair_a2a::{delivery_version, SupportClient, SUPPORT_EXTENSION};
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let config: serde_json::Value = serde_json::from_str(&input)?;
    let field = |key: &str| config[key].as_str().ok_or("invalid fixture configuration");
    let user = SupportClient::new(
        field("user_endpoint")?,
        field("user_token")?,
        field("session")?,
    )?;
    let admin = SupportClient::new(
        field("admin_endpoint")?,
        field("admin_token")?,
        field("session")?,
    )?;
    let task = user
        .submit("Inspect synthetic fixture", "rust-request-1", None)
        .await?;
    let retry = user
        .submit("Inspect synthetic fixture", "rust-request-1", None)
        .await?;
    if task.id != retry.id {
        return Err("duplicate task".into());
    }
    let incoming = admin.pending(&task.id).await?;
    if incoming.len() != 1 {
        return Err("missing initial request".into());
    }
    admin.acknowledge(&task.id, 1).await?;
    if !admin.pending(&task.id).await?.is_empty() {
        return Err("handled request redelivered".into());
    }
    admin
        .publish(
            &task.id,
            "Synthetic work in progress",
            "rust-progress-1",
            "progress",
        )
        .await?;
    // Wait for durable executor application; transport does not execute work.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let events = user.pending(&task.id).await?;
        if let Some(StreamResponse::StatusUpdate(update)) = events.last() {
            if update.status.state == TaskState::Working {
                let metadata = update.metadata.as_ref().ok_or("missing metadata")?;
                if metadata[SUPPORT_EXTENSION]["phase"] != "progress"
                    || delivery_version(events.last().ok_or("missing event")?)? != 2
                {
                    return Err(format!(
                        "phase or delivery cursor lost: {:?}",
                        metadata.get(SUPPORT_EXTENSION)
                    )
                    .into());
                }
                user.acknowledge(&task.id, 2).await?;
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err("progress not delivered".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    admin
        .publish(
            &task.id,
            "Synthetic work completed",
            "rust-answer-1",
            "answer",
        )
        .await?;
    loop {
        let events = user.pending(&task.id).await?;
        if let Some(StreamResponse::StatusUpdate(update)) = events.last() {
            if update.status.state == TaskState::Completed {
                user.acknowledge(&task.id, 3).await?;
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err("result not delivered".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    if !user.pending(&task.id).await?.is_empty() {
        return Err("handled result redelivered".into());
    }
    println!("PAIR_A2A_AUTHENTICATED_RUST_PASS");
    let generation = "33333333333333333333333333333333";
    user.presence(Some("working"), Some(generation), None)
        .await?;
    let notice = admin.presence(None, None, None).await?;
    if notice["presence"]["role"] != "user" || notice["presence"]["phase"] != "working" {
        return Err("missing scoped presence".into());
    }
    admin.presence(None, None, Some(1)).await?;
    user.presence(
        Some("offline"),
        Some("44444444444444444444444444444444"),
        None,
    )
    .await?;
    if !admin.presence(None, None, None).await?["presence"].is_null() {
        return Err("stale detach replaced current state".into());
    }
    user.presence(Some("offline"), Some(generation), None)
        .await?;
    if admin.presence(None, None, None).await?["presence"]["phase"] != "offline" {
        return Err("offline observation lost".into());
    }
    admin.presence(None, None, Some(2)).await?;
    println!("PAIR_A2A_PRESENCE_PASS");
    std::thread::spawn(move || conversation_fixture(config))
        .join()
        .map_err(|_| "conversation fixture panicked")?
        .map_err(|error| format!("conversation CLI operation fixture failed: {error}"))?;
    Ok(())
}

fn conversation_fixture(config: serde_json::Value) -> Result<(), String> {
    use jz_plugin_common::pair_a2a_session::Conversation;
    let run = || -> Result<(), Box<dyn std::error::Error>> {
        let field = |key: &str| config[key].as_str().ok_or("invalid fixture configuration");
        let user = Conversation::new(field("base")?, "anychat", field("session")?, false)?;
        let admin = Conversation::new(field("base")?, "anychat", field("session")?, true)?;
        let user_token = field("user_token")?;
        let admin_token = field("admin_token")?;
        // Drain the previous low-level probe's remaining admin-side events.
        for event in admin.pending(admin_token)? {
            admin.acknowledge(
                admin_token,
                event["ack_ref"].as_str().ok_or("missing receipt")?,
            )?;
        }
        for event in user.pending(user_token)? {
            user.acknowledge(
                user_token,
                event["ack_ref"].as_str().ok_or("missing receipt")?,
            )?;
        }
        let sent = admin.send(
            admin_token,
            "Inspect the current synthetic device",
            "conversation-request",
            "question",
            None,
        )?;
        let task_ref = sent["task_ref"].as_str().ok_or("missing task reference")?;
        if !admin.pending(admin_token)?.is_empty() {
            return Err("requester received own message".into());
        }
        let incoming = user.pending(user_token)?;
        if incoming.len() != 1 || incoming[0]["task_ref"] != task_ref {
            return Err("destination did not discover task".into());
        }
        let receipt = incoming[0]["ack_ref"].as_str().ok_or("missing receipt")?;
        let observer_config = config.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let observer = std::thread::spawn(move || -> Result<std::time::Duration, String> {
            let read = |key: &str| {
                observer_config[key]
                    .as_str()
                    .ok_or("missing observer configuration")
            };
            let transport = Conversation::new(read("base")?, "anychat", read("session")?, true)
                .map_err(|e| e.to_string())?;
            let started = std::time::Instant::now();
            ready_tx.send(()).map_err(|_| "observer signal failed")?;
            transport
                .wait_for_update(read("admin_token")?, std::time::Duration::from_secs(15))
                .map_err(|e| e.to_string())?;
            Ok(started.elapsed())
        });
        ready_rx.recv_timeout(std::time::Duration::from_secs(2))?;
        std::thread::sleep(std::time::Duration::from_millis(500));
        user.send(
            user_token,
            "Synthetic device check completed",
            "conversation-answer",
            "answer",
            Some(task_ref),
        )?;
        user.acknowledge(user_token, receipt)?;
        let elapsed = observer.join().map_err(|_| "observer panicked")??;
        if elapsed >= std::time::Duration::from_secs(5)
            || elapsed < std::time::Duration::from_millis(450)
        {
            return Err("SSE did not wake on the newly published result".into());
        }
        println!("PAIR_A2A_SSE_WAKE_PASS");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let reply = admin.pending(admin_token)?;
            if !reply.is_empty() {
                if reply[0]["task_ref"] != task_ref || reply[0]["sender"] != "user" {
                    return Err("wrong reply scope".into());
                }
                admin.acknowledge(
                    admin_token,
                    reply[0]["ack_ref"].as_str().ok_or("missing receipt")?,
                )?;
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("reply timeout".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if !admin.pending(admin_token)?.is_empty() || !user.pending(user_token)?.is_empty() {
            return Err("handled conversation redelivered".into());
        }
        println!("PAIR_A2A_CONVERSATION_PASS");
        Ok(())
    };
    run().map_err(|e| e.to_string())
}
