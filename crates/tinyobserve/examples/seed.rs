//! Seeds a running tinyobserve with OTLP data for the browser tests.
//! Usage: seed <ingest-addr> <ingest-token>
use std::io::{Read, Write};
use std::net::TcpStream;
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use prost::Message;
use tinyobserve_telemetry_otlp::any_value::Value as Wire;
use tinyobserve_telemetry_otlp::{
    AnyValue, ExportLogsServiceRequest, ExportMetricsServiceRequest, Gauge, KeyValue, LogRecord,
    Metric, NumberDataPoint, Resource, ResourceLogs, ResourceMetrics, ScopeLogs, ScopeMetrics,
    Summary, SummaryDataPoint, ValueAtQuantile, metric, number_data_point,
};

const SEC: u64 = 1_000_000_000;
const MIN: u64 = 60 * SEC;

fn main() {
    let mut args = std::env::args().skip(1);
    let addr = args.next().expect("ingest addr");
    let token = args.next().expect("ingest token");
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap();

    let info = |i: u64| LogRecord {
        time_unix_nano: now - MIN - (150 - i) * 20 * SEC,
        severity_number: 9,
        severity_text: "INFO".into(),
        body: string(&format!("order {i} placed")),
        ..Default::default()
    };
    let error = |env: &str, n: u64, body: &str, flag: &str| LogRecord {
        time_unix_nano: now - (n + 1) * MIN,
        severity_number: 17,
        severity_text: "ERROR".into(),
        body: string(&format!("{body} ({env})")),
        attributes: vec![attr("flag=checkout.v2", flag)],
        ..Default::default()
    };
    let logs_for = |env: &str, parity: u64| {
        let mut records: Vec<_> = (1..=150).filter(|i| i % 2 == parity).map(info).collect();
        records.extend((0..3).map(|n| error(env, n, "payment declined", " on ")));
        let mut expired = error(env, 3, "card expired", "on");
        expired.attributes.push(attr("\"tier\"", "gold"));
        let id = 9_007_199_254_740_992 + i64::from(parity == 1);
        expired.attributes.push(kv("order.id", Wire::IntValue(id)));
        expired.attributes.push(kv("ratio", Wire::DoubleValue(1.0)));
        records.push(expired);
        ResourceLogs {
            resource: Some(resource(env)),
            scope_logs: vec![ScopeLogs {
                scope: None,
                log_records: records,
            }],
        }
    };
    post(
        &addr,
        &token,
        "/v1/logs",
        ExportLogsServiceRequest {
            resource_logs: vec![logs_for("production", 1), logs_for("staging", 0)],
        }
        .encode_to_vec(),
    );

    let minutes = || (1..=55).rev().map(|m| now - m * MIN);
    let gauge = |name: &str, unit: &str, points: Vec<NumberDataPoint>| Metric {
        name: name.into(),
        unit: unit.into(),
        data: Some(metric::Data::Gauge(Gauge {
            data_points: points,
        })),
    };
    let point = |time: u64, key: &str, tag: &str, value: f64| NumberDataPoint {
        time_unix_nano: time,
        value: Some(number_data_point::Value::AsDouble(value)),
        attributes: vec![attr(key, tag)],
        ..Default::default()
    };
    let metrics_for = |env: &str, metrics: Vec<Metric>| ResourceMetrics {
        resource: Some(resource(env)),
        scope_metrics: vec![ScopeMetrics {
            scope: None,
            metrics,
        }],
    };
    let latency = |route: &str, value: f64| {
        gauge(
            "checkout.latency",
            "s",
            minutes()
                .map(|t| point(t, "http.route", route, value))
                .collect(),
        )
    };
    let tagged = |name: &str, attributes: Vec<KeyValue>| {
        gauge(
            name,
            "1",
            minutes()
                .map(|t| NumberDataPoint {
                    time_unix_nano: t,
                    value: Some(number_data_point::Value::AsDouble(1.0)),
                    attributes: attributes.clone(),
                    ..Default::default()
                })
                .collect(),
        )
    };
    let flagged = |flag: &str, id: i64| {
        tagged(
            "checkout.flagged",
            vec![
                attr("flag=checkout.v2", flag),
                kv("order.id", Wire::IntValue(id)),
            ],
        )
    };
    let ratio = |value: Wire| tagged("checkout.ratio", vec![kv("ratio", value)]);
    let depth = gauge(
        "queue.depth",
        "1",
        (1..=9)
            .flat_map(|q| minutes().map(move |t| (q, t)))
            .map(|(q, t)| point(t, "queue", &format!("q{q}"), f64::from(q)))
            .collect(),
    );
    let gc = Metric {
        name: "go_gc_duration_seconds".into(),
        unit: "s".into(),
        data: Some(metric::Data::Summary(Summary {
            data_points: minutes()
                .zip(1u64..)
                .map(|(t, n)| SummaryDataPoint {
                    start_time_unix_nano: now - 56 * MIN,
                    time_unix_nano: t,
                    count: 100 * n,
                    sum: 0.5 * n as f64,
                    quantile_values: [(0.5, 0.002), (0.75, 0.003), (0.95, 0.004), (0.99, 0.008)]
                        .map(|(quantile, value)| ValueAtQuantile { quantile, value })
                        .to_vec(),
                    attributes: vec![attr("gc.phase", "mark")],
                    flags: 0,
                })
                .collect(),
        })),
    };
    post(
        &addr,
        &token,
        "/v1/metrics",
        ExportMetricsServiceRequest {
            resource_metrics: vec![
                metrics_for(
                    "production",
                    vec![
                        latency("/pay", 0.2),
                        depth,
                        gc,
                        flagged("on", 9_007_199_254_740_993),
                        ratio(Wire::DoubleValue(1.0)),
                    ],
                ),
                metrics_for(
                    "staging",
                    vec![
                        latency("/cart", 0.8),
                        flagged("off", 9_007_199_254_740_992),
                        ratio(Wire::IntValue(1)),
                    ],
                ),
            ],
        }
        .encode_to_vec(),
    );
}

fn string(value: &str) -> Option<AnyValue> {
    Some(AnyValue {
        value: Some(Wire::StringValue(value.into())),
    })
}

fn attr(key: &str, value: &str) -> KeyValue {
    kv(key, Wire::StringValue(value.into()))
}

fn kv(key: &str, value: Wire) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
    }
}

fn resource(env: &str) -> Resource {
    Resource {
        attributes: vec![
            attr("service.name", "checkout"),
            attr("deployment.environment", env),
        ],
    }
}

fn post(addr: &str, token: &str, path: &str, body: Vec<u8>) {
    let mut stream = (0..50)
        .find_map(|_| {
            TcpStream::connect(addr).ok().or_else(|| {
                sleep(Duration::from_millis(200));
                None
            })
        })
        .unwrap_or_else(|| panic!("cannot connect to {addr}"));
    let head = format!(
        "POST {path} HTTP/1.1\r\nhost: tinyobserve\r\nconnection: close\r\nauthorization: Bearer {token}\r\ncontent-type: application/x-protobuf\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(&body).unwrap();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let status = text.lines().next().unwrap_or("");
    assert!(status.split(' ').nth(1) == Some("200"), "{path}: {status}");
}
