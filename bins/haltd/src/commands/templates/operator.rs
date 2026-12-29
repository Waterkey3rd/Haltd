use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn main() -> io::Result<()> {
    let mut streaming = false;
    for line in io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line?)?;
        match msg["type"].as_str() {
            Some("init") => {
                assert_eq!(msg["readOnly"], true);
                streaming = msg["streaming"] == true;
            }
            Some("batch") => {
                for event in msg["events"].as_array().expect("batch events") {
                    if event["kind"] != "sample" {
                        continue;
                    }
                    println!(
                        "{}",
                        json!({
                            "type": "waveformPoint", "trackId": "derived.abs_iq", "trackName": "|iq|",
                            "unit": event["unit"],
                            "point": {
                                "tNs": event["hostCaptureNs"], "value": event["value"].as_f64().map(f64::abs),
                                "invalid": event["invalid"], "clockEpoch": event["clockEpoch"],
                                "timeQuality": event["timeQuality"], "tentative": streaming,
                                "evidence": { "sourceId": event["sourceId"], "sourceSeq": event["sourceSeq"] }
                            }
                        })
                    );
                }
                if streaming {
                    println!("{}", json!({"type":"batchDone"}));
                }
            }
            Some("finish") => {
                println!("{}", json!({"type":"done"}));
                return io::stdout().flush();
            }
            _ => panic!("unexpected host message"),
        }
        io::stdout().flush()?;
    }
    Ok(())
}
