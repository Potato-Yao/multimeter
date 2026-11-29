use std::sync::Arc;
use std::time::Duration;

use futures_util::SinkExt;
use futures_util::StreamExt;
use multimeter::api::{
    ApiBootstrap, ApiOptions, ApiServer, BatteryInfo, CpuInfo, GpuInfo, HardwareSnapshot,
    InfoSection, InfoSource, MachineCpuInfo, MachineInfo, MachineSystemInfo, MemoryInfo,
    ProcessInfo, ProviderCapabilities, ProviderError, ProviderStatus,
};
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

struct FakeInfoSource;

impl InfoSource for FakeInfoSource {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            sysinfo: ProviderStatus::available(),
            nvml: ProviderStatus::available(),
            cpu_power: ProviderStatus::available(),
            battery: ProviderStatus::available(),
        }
    }

    fn machine_info(&self) -> MachineInfo {
        MachineInfo {
            cpu: MachineCpuInfo {
                model: Some("Example CPU".to_owned()),
                physical_cores: Some(4),
                logical_cores: Some(8),
            },
            gpus: vec!["Example GPU".to_owned()],
            memory_total_bytes: Some(16 * 1024 * 1024 * 1024),
            system: MachineSystemInfo {
                name: Some("Example OS".to_owned()),
                version: Some("1".to_owned()),
                long_version: Some("Example OS 1".to_owned()),
                architecture: "x86_64".to_owned(),
            },
            has_dxcompiler_dll: true,
        }
    }

    fn snapshot(&self, sections: &[InfoSection]) -> Result<HardwareSnapshot, ProviderError> {
        Ok(HardwareSnapshot {
            cpu: sections.contains(&InfoSection::Cpu).then(|| CpuInfo {
                brand: Some("Example CPU".to_owned()),
                physical_cores: Some(4),
                logical_cores: 8,
                usage_percent: 25.0,
                frequency_mhz: 3_200,
                power_watts: Some(40.0),
                ..CpuInfo::default()
            }),
            memory: sections
                .contains(&InfoSection::Memory)
                .then_some(MemoryInfo {
                    total_bytes: 16 * 1024 * 1024 * 1024,
                    used_bytes: 4 * 1024 * 1024 * 1024,
                    available_bytes: 12 * 1024 * 1024 * 1024,
                    ..MemoryInfo::default()
                }),
            process: sections
                .contains(&InfoSection::Process)
                .then_some(ProcessInfo {
                    pid: 1_234,
                    cpu_usage_percent: 12.5,
                    memory_bytes: 64 * 1024 * 1024,
                }),
            gpus: sections.contains(&InfoSection::Gpus).then(|| {
                vec![GpuInfo {
                    index: 0,
                    name: "Example GPU".to_owned(),
                    power_watts: Some(75.0),
                    ..GpuInfo::default()
                }]
            }),
            batteries: sections
                .contains(&InfoSection::Batteries)
                .then_some(vec![BatteryInfo {
                    index: 0,
                    vendor: Some("Example Vendor".to_owned()),
                    model: Some("Example Battery".to_owned()),
                    technology: "lithium-ion".to_owned(),
                    state: "discharging".to_owned(),
                    state_of_charge_percent: Some(73.4),
                    time_to_empty_seconds: Some(11_640),
                    ..BatteryInfo::default()
                }]),
            ..HardwareSnapshot::default()
        })
    }
}

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn spawn_server() -> (
    ApiBootstrap,
    JoinHandle<Result<(), multimeter::api::ApiError>>,
) {
    let (server, bootstrap) = ApiServer::bind(Arc::new(FakeInfoSource), ApiOptions::default())
        .await
        .expect("server should bind");
    let task = tokio::spawn(server.run());
    (bootstrap, task)
}

async fn connect(bootstrap: &ApiBootstrap) -> Client {
    let (mut websocket, _) = connect_async(bootstrap.websocket_url())
        .await
        .expect("websocket should connect");
    send(
        &mut websocket,
        json!({
            "type": "authenticate",
            "token": bootstrap.token()
        }),
    )
    .await;
    websocket
}

async fn send(socket: &mut Client, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .expect("message should send");
}

async fn next_json(socket: &mut Client) -> Value {
    next_json_with_timeout(socket, Duration::from_secs(1)).await
}

async fn next_json_with_timeout(socket: &mut Client, wait: Duration) -> Value {
    let message = timeout(wait, socket.next())
        .await
        .expect("message should arrive before timeout")
        .expect("socket should remain open")
        .expect("message should be valid");
    match message {
        Message::Text(text) => serde_json::from_str(text.as_str()).expect("JSON message"),
        other => panic!("expected text message, got {other:?}"),
    }
}

#[tokio::test]
async fn supports_query_seeking_pause_and_shutdown() {
    let (bootstrap, server_task) = spawn_server().await;
    let launch_url = bootstrap
        .configured_launch_url()
        .expect("configured launch URL should serialize");
    assert!(launch_url.starts_with(multimeter::config::FRONTEND_BASE_URL));
    assert!(launch_url.contains("#multimeter="));

    let mut socket = connect(&bootstrap).await;

    let ready = next_json(&mut socket).await;
    assert_eq!(ready["type"], "event");
    assert_eq!(ready["event"], "session.ready");
    assert_eq!(ready["data"]["state"], "idle");
    assert_eq!(ready["data"]["cpu_test"]["state"], "idle");
    assert_eq!(ready["data"]["gpu_test"]["state"], "idle");
    assert_eq!(ready["data"]["machine"]["cpu"]["model"], "Example CPU");
    assert_eq!(ready["data"]["machine"]["cpu"]["physical_cores"], 4);
    assert_eq!(ready["data"]["machine"]["cpu"]["logical_cores"], 8);
    assert_eq!(ready["data"]["machine"]["gpus"], json!(["Example GPU"]));
    assert_eq!(
        ready["data"]["machine"]["memory_total_bytes"],
        16_u64 * 1024 * 1024 * 1024
    );
    assert_eq!(ready["data"]["machine"]["system"]["name"], "Example OS");
    assert_eq!(ready["data"]["machine"]["system"]["version"], "1");
    assert_eq!(
        ready["data"]["machine"]["system"]["long_version"],
        "Example OS 1"
    );
    assert_eq!(ready["data"]["machine"]["system"]["architecture"], "x86_64");
    assert_eq!(ready["data"]["machine"]["has_dxcompiler_dll"], true);
    assert_eq!(ready["data"]["providers"]["sysinfo"]["available"], true);
    assert_eq!(ready["data"]["providers"]["nvml"]["available"], true);
    assert_eq!(ready["data"]["providers"]["cpu_power"]["available"], true);
    assert_eq!(ready["data"]["providers"]["battery"]["available"], true);

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "query-1",
            "command": "info.query",
            "params": {
                "sections": ["cpu", "self", "memory", "gpus", "batteries"]
            }
        }),
    )
    .await;
    let query_response = next_json(&mut socket).await;
    assert_eq!(query_response["id"], "query-1");
    assert_eq!(query_response["ok"], true);
    assert_eq!(
        query_response["result"]["snapshot"]["cpu"]["logical_cores"],
        8
    );
    assert_eq!(
        query_response["result"]["snapshot"]["cpu"]["power_watts"],
        40.0
    );
    assert_eq!(query_response["result"]["snapshot"]["self"]["pid"], 1_234);
    assert_eq!(
        query_response["result"]["snapshot"]["self"]["cpu_usage_percent"],
        12.5
    );
    assert_eq!(
        query_response["result"]["snapshot"]["self"]["memory_bytes"],
        67_108_864
    );
    assert_eq!(
        query_response["result"]["snapshot"]["gpus"][0]["power_watts"],
        75.0
    );
    assert_eq!(
        query_response["result"]["snapshot"]["batteries"][0]["state"],
        "discharging"
    );
    assert!(
        (query_response["result"]["snapshot"]["batteries"][0]["state_of_charge_percent"]
            .as_f64()
            .expect("charge should be numeric")
            - 73.4)
            .abs()
            < 0.001
    );

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "start-1",
            "command": "seeking.start",
            "params": {
                "interval_ms": 250,
                "sections": ["cpu"]
            }
        }),
    )
    .await;
    let start_response = next_json(&mut socket).await;
    assert_eq!(start_response["id"], "start-1");
    assert_eq!(start_response["result"]["state"], "seeking");
    assert_eq!(start_response["result"]["interval_ms"], 250);
    assert_eq!(next_json(&mut socket).await["data"]["state"], "seeking");
    let initial_snapshot = next_json(&mut socket).await;
    assert_eq!(initial_snapshot["event"], "info.snapshot");
    assert!(initial_snapshot["data"].get("machine").is_none());

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "pause-1",
            "command": "seeking.pause",
            "params": {}
        }),
    )
    .await;
    let pause_response = next_json(&mut socket).await;
    assert_eq!(pause_response["id"], "pause-1");
    assert_eq!(pause_response["result"]["state"], "paused");
    assert_eq!(next_json(&mut socket).await["data"]["state"], "paused");
    assert!(
        timeout(Duration::from_millis(400), socket.next())
            .await
            .is_err(),
        "no snapshots should arrive while paused"
    );

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "query-2",
            "command": "info.query",
            "params": {}
        }),
    )
    .await;
    assert_eq!(next_json(&mut socket).await["id"], "query-2");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "shutdown-1",
            "command": "app.shutdown",
            "params": {}
        }),
    )
    .await;
    let shutdown_response = next_json(&mut socket).await;
    assert_eq!(shutdown_response["id"], "shutdown-1");
    assert_eq!(shutdown_response["result"]["state"], "closing");
    assert_eq!(next_json(&mut socket).await["data"]["state"], "closing");
    let closed = next_json(&mut socket).await;
    assert_eq!(closed["event"], "session.closed");
    assert_eq!(closed["data"]["reason"], "shutdown");

    timeout(Duration::from_secs(1), server_task)
        .await
        .expect("server should stop")
        .expect("server task should not panic")
        .expect("server should stop cleanly");
}

#[tokio::test]
async fn supports_infinite_cpu_test_start_and_stop() {
    let (bootstrap, server_task) = spawn_server().await;
    let mut socket = connect(&bootstrap).await;
    let ready = next_json(&mut socket).await;
    assert_eq!(ready["data"]["cpu_test"]["state"], "idle");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "cpu-start-1",
            "command": "cpu_test.start",
            "params": {}
        }),
    )
    .await;
    let start_response = next_json(&mut socket).await;
    assert_eq!(start_response["id"], "cpu-start-1");
    assert_eq!(start_response["ok"], true);
    assert_eq!(start_response["result"]["state"], "running");
    let worker_count = start_response["result"]["worker_count"]
        .as_u64()
        .expect("worker count should be an integer");
    assert!(worker_count > 0);
    assert_eq!(next_json(&mut socket).await["data"]["state"], "running");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "cpu-start-2",
            "command": "cpu_test.start",
            "params": {}
        }),
    )
    .await;
    let repeated_start = next_json(&mut socket).await;
    assert_eq!(repeated_start["id"], "cpu-start-2");
    assert_eq!(repeated_start["result"]["state"], "running");
    assert_eq!(repeated_start["result"]["worker_count"], worker_count);

    tokio::time::sleep(Duration::from_millis(20)).await;
    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "cpu-stop-1",
            "command": "cpu_test.stop",
            "params": {}
        }),
    )
    .await;
    let stop_response = next_json(&mut socket).await;
    assert_eq!(stop_response["id"], "cpu-stop-1");
    assert_eq!(stop_response["ok"], true);
    assert_eq!(stop_response["result"]["state"], "idle");
    assert_eq!(
        stop_response["result"]["result"]["worker_count"],
        worker_count
    );
    assert!(
        stop_response["result"]["result"]["batch_size"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(next_json(&mut socket).await["data"]["state"], "idle");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "cpu-stop-2",
            "command": "cpu_test.stop",
            "params": {}
        }),
    )
    .await;
    let repeated_stop = next_json(&mut socket).await;
    assert_eq!(repeated_stop["id"], "cpu-stop-2");
    assert_eq!(repeated_stop["result"]["state"], "idle");
    assert!(repeated_stop["result"]["result"].is_null());
    assert_eq!(next_json(&mut socket).await["data"]["state"], "idle");

    server_task.abort();
}

#[tokio::test]
async fn supports_gpu_test_start_and_stop_when_available() {
    let (bootstrap, server_task) = spawn_server().await;
    let mut socket = connect(&bootstrap).await;
    let ready = next_json(&mut socket).await;
    assert_eq!(ready["data"]["gpu_test"]["state"], "idle");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "gpu-stop-empty",
            "command": "gpu_test.stop",
            "params": {}
        }),
    )
    .await;
    let empty_stop = next_json(&mut socket).await;
    assert_eq!(empty_stop["id"], "gpu-stop-empty");
    assert_eq!(empty_stop["result"]["state"], "idle");
    assert!(empty_stop["result"]["result"].is_null());
    assert_eq!(next_json(&mut socket).await["data"]["state"], "idle");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "gpu-start-1",
            "command": "gpu_test.start",
            "params": {}
        }),
    )
    .await;
    let start_response = next_json_with_timeout(&mut socket, Duration::from_secs(5)).await;
    assert_eq!(start_response["id"], "gpu-start-1");

    if start_response["ok"] == false {
        assert_eq!(
            start_response["error"]["code"], "gpu_test_unavailable",
            "unexpected GPU startup error: {start_response}"
        );
        server_task.abort();
        return;
    }

    assert_eq!(start_response["result"]["state"], "running");
    assert!(
        start_response["result"]["adapter"]["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty())
    );
    assert!(
        start_response["result"]["adapter"]["backend"]
            .as_str()
            .is_some_and(|backend| !backend.is_empty())
    );
    assert_ne!(start_response["result"]["adapter"]["device_type"], "cpu");
    assert_eq!(next_json(&mut socket).await["data"]["state"], "running");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "gpu-start-2",
            "command": "gpu_test.start",
            "params": {}
        }),
    )
    .await;
    let repeated_start = next_json(&mut socket).await;
    assert_eq!(repeated_start["id"], "gpu-start-2");
    assert_eq!(repeated_start["result"]["state"], "running");
    assert_eq!(
        repeated_start["result"]["adapter"],
        start_response["result"]["adapter"]
    );

    tokio::time::sleep(Duration::from_millis(50)).await;
    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "gpu-stop-1",
            "command": "gpu_test.stop",
            "params": {}
        }),
    )
    .await;
    let stop_response = next_json_with_timeout(&mut socket, Duration::from_secs(5)).await;
    assert_eq!(stop_response["id"], "gpu-stop-1");
    assert_eq!(stop_response["ok"], true);
    assert_eq!(stop_response["result"]["state"], "idle");
    assert!(
        stop_response["result"]["result"]["dispatch_count"]
            .as_u64()
            .is_some_and(|dispatch_count| dispatch_count > 0)
    );
    assert!(
        stop_response["result"]["result"]["element_rounds"]
            .as_u64()
            .is_some_and(|element_rounds| element_rounds > 0)
    );
    assert_eq!(next_json(&mut socket).await["data"]["state"], "idle");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "gpu-stop-2",
            "command": "gpu_test.stop",
            "params": {}
        }),
    )
    .await;
    let repeated_stop = next_json(&mut socket).await;
    assert_eq!(repeated_stop["id"], "gpu-stop-2");
    assert_eq!(repeated_stop["result"]["state"], "idle");
    assert!(repeated_stop["result"]["result"].is_null());
    assert_eq!(next_json(&mut socket).await["data"]["state"], "idle");

    server_task.abort();
}

#[tokio::test]
async fn rejects_invalid_interval() {
    let (bootstrap, server_task) = spawn_server().await;
    let mut socket = connect(&bootstrap).await;
    assert_eq!(next_json(&mut socket).await["event"], "session.ready");

    send(
        &mut socket,
        json!({
            "type": "command",
            "id": "start-invalid",
            "command": "seeking.start",
            "params": {
                "interval_ms": 10
            }
        }),
    )
    .await;
    let invalid = next_json(&mut socket).await;
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["error"]["code"], "invalid_request");

    server_task.abort();
}

#[tokio::test]
async fn rejects_invalid_authentication() {
    let (bootstrap, server_task) = spawn_server().await;
    let (mut invalid_socket, _) = connect_async(bootstrap.websocket_url())
        .await
        .expect("websocket should connect");
    send(
        &mut invalid_socket,
        json!({
            "type": "authenticate",
            "token": "wrong-token"
        }),
    )
    .await;
    let rejection = timeout(Duration::from_secs(1), invalid_socket.next())
        .await
        .expect("authentication should fail promptly")
        .expect("socket should close")
        .expect("close should be a websocket message");
    assert!(matches!(rejection, Message::Close(_)));

    server_task.abort();
}
