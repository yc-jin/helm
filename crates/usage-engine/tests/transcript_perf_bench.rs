use std::{
    fs,
    path::Path,
    time::Instant,
};
use usage_engine::transcript::{
    self, clear_find_cache, FindRequest, PartField, PartRequest, TranscriptControl,
};

// Minimal valid 1x1 PNG (67 bytes) padded with benign comment-like trailing chunk?
// Better: real valid PNG header + IHDR + IDAT + IEND (~4 KB via tEXt chunk) so sniff + base64 reflect realistic image reads.
fn synthetic_png_bytes(seed: usize, pad_bytes: usize) -> Vec<u8> {
    // Valid 1x1 RGBA PNG
    let mut png: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG sig
        0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R', // IHDR
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00,
        0x1F, 0x15, 0xC4, 0x89,
        0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', // IDAT
        0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01,
        0x0D, 0x0A, 0x2D, 0xB4,
        0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', // IEND
        0xAE, 0x42, 0x60, 0x82,
    ];
    // Append realistic image size payload before IEND? Not needed for sniff (header check only) or base64 throughput,
    // wait: keep strictly valid PNG by inserting padding bytes right after IEND only if unused; better: build valid tEXt chunk before IEND.
    let iend = png.split_off(png.len() - 12);
    let data_len = pad_bytes.max(16);
    let mut payload = Vec::with_capacity(data_len);
    payload.extend_from_slice(b"Comment\0");
    for i in 8..data_len {
        payload.push(b'a' + ((seed + i) % 26) as u8);
    }
    png.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    png.extend_from_slice(b"tEXt");
    png.extend_from_slice(&payload);
    png.extend_from_slice(&0u32.to_be_bytes()); // CRC placeholder (not validated by sniff/base64)
    png.extend_from_slice(&iend);
    png
}

fn build_heavy_antigravity_fixture(root: &Path, conv_id: &str) -> (String, usize) {
    let conv_dir = root.join("brain").join(conv_id);
    let logs_dir = conv_dir.join(".system_generated").join("logs");
    let media_dir = conv_dir.join(".user_uploaded");
    fs::create_dir_all(&logs_dir).unwrap();
    fs::create_dir_all(&media_dir).unwrap();

    // 61 realistic local PNG images (~64 KB each = ~3.9 MB total)
    let mut image_paths = Vec::with_capacity(61);
    for i in 0..61 {
        let img = media_dir.join(format!("shot_{i:02}.png"));
        fs::write(&img, synthetic_png_bytes(i, 64 * 1024)).unwrap();
        image_paths.push(img);
    }

    // 73 turns, 4761 tool calls (~65/turn), 60 failures, 520 changed files, 61 images.
    let turns = 73usize;
    let total_tools = 4761usize;
    let mut lines = String::with_capacity(8 * 1024 * 1024);
    let mut step_index = 1usize;
    let mut tool_emitted = 0usize;
    let mut fail_emitted = 0usize;
    let mut file_emitted = 0usize;
    let mut img_emitted = 0usize;

    let mut push_json = |v: serde_json::Value| {
        lines.push_str(&v.to_string());
        lines.push('\n');
    };

    for turn in 0..turns {
        let ts = format!("2026-12-24T{:02}:{:02}:00Z", 10 + (turn / 60), turn % 60);
        // Attach 1 or 2 images across turns until 61 images emitted
        let mut media = Vec::new();
        if img_emitted < 61 {
            let take = if turn < 10 && img_emitted + 2 <= 61 { 2 } else { 1 };
            for _ in 0..take {
                if img_emitted < 61 {
                    let p = &image_paths[img_emitted];
                    media.push(serde_json::json!({
                        "uri": p.to_string_lossy(),
                        "mime_type": "image/png"
                    }));
                    img_emitted += 1;
                }
            }
        }
        push_json(serde_json::json!({
            "step_index": step_index,
            "type": "USER_INPUT",
            "content": format!("<USER_REQUEST>第 {} 轮需求排查与性能优化</USER_REQUEST>", turn + 1),
            "media": media,
            "created_at": ts,
        }));
        step_index += 1;

        let remaining_turns = turns - turn;
        let remaining_tools = total_tools - tool_emitted;
        let tools_this_turn = remaining_tools / remaining_turns;

        // Group tools into batches of 5 per PLANNER_RESPONSE
        let mut batch_left = tools_this_turn;
        let mut batch_no = 0usize;
        while batch_left > 0 {
            let batch_size = batch_left.min(5);
            let mut calls = Vec::with_capacity(batch_size);
            let mut results = Vec::with_capacity(batch_size);
            for slot in 0..batch_size {
                let global_tool = tool_emitted + slot;
                let is_file = file_emitted < 520 && global_tool % 9 == 0;
                let is_fail = !is_file && fail_emitted < 60 && global_tool % 67 == 5;
                if is_file {
                    let fidx = file_emitted;
                    file_emitted += 1;
                    let rel = format!("ui/src/pages/mod_{}/file_{}.tsx", fidx / 20, fidx);
                    if fidx % 5 == 0 {
                        // write_to_file created-file link test (tests written_map across steps!)
                        let abs = format!("e:/workspace/helm/{rel}");
                        let body = (0..30)
                            .map(|l| format!("export const line_{fidx}_{l} = 'payload_{l}';"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        calls.push(serde_json::json!({
                            "name": "write_to_file",
                            "args": {
                                "TargetFile": abs,
                                "CodeContent": body,
                            }
                        }));
                        results.push((
                            "CODE_ACTION",
                            "DONE",
                            format!("Created file file:///{abs} with requested content"),
                        ));
                    } else {
                        calls.push(serde_json::json!({
                            "name": "replace_file_content",
                            "args": {
                                "TargetFile": format!("e:/workspace/helm/{rel}"),
                                "TargetContent": "const oldVal = 1;\nreturn oldVal;",
                                "ReplacementContent": "const newVal = 2;\nreturn newVal;",
                            }
                        }));
                        results.push((
                            "CODE_ACTION",
                            "DONE",
                            format!(
                                "Applied replace_file_content tool to: {rel}.\n[diff_block_start]\n@@ -1,2 +1,2 @@\n-const oldVal = 1;\n-return oldVal;\n+const newVal = 2;\n+return newVal;\n[diff_block_end]"
                            ),
                        ));
                    }
                } else if is_fail {
                    fail_emitted += 1;
                    calls.push(serde_json::json!({
                        "name": "run_command",
                        "args": {
                            "CommandLine": format!("npm run check --filter=turn-{turn}-step-{slot}")
                        }
                    }));
                    results.push((
                        "RUN_COMMAND",
                        "ERROR",
                        format!("The command failed with exit code: 1\nError: synthetic check failed at tool {global_tool}\nstack line 1\nstack line 2"),
                    ));
                } else {
                    calls.push(serde_json::json!({
                        "name": "view_file",
                        "args": {
                            "AbsolutePath": format!("e:/workspace/helm/crates/mod_{}.rs", global_tool % 40)
                        }
                    }));
                    results.push((
                        "VIEW_FILE",
                        "DONE",
                        format!("Showing lines 1-40 of crates/mod_{}.rs\nfn sample_{global_tool}() {{ /* synthetic body */ }}", global_tool % 40),
                    ));
                }
            }
            push_json(serde_json::json!({
                "step_index": step_index,
                "type": "PLANNER_RESPONSE",
                "content": if batch_no == 0 { format!("开始处理第 {} 轮任务，准备检查相关文件并执行更新。", turn + 1) } else { String::new() },
                "thinking": format!("Analyzing turn {} batch {} across {} tool calls...", turn + 1, batch_no, batch_size),
                "tool_calls": calls,
                "input_tokens": 1200,
                "output_tokens": 350,
                "cache_read_tokens": 900,
                "created_at": ts,
            }));
            step_index += 1;
            for (kind, status, content) in results {
                push_json(serde_json::json!({
                    "step_index": step_index,
                    "type": kind,
                    "status": status,
                    "content": content,
                    "created_at": ts,
                }));
                step_index += 1;
            }
            tool_emitted += batch_size;
            batch_left -= batch_size;
            batch_no += 1;
        }

        push_json(serde_json::json!({
            "step_index": step_index,
            "type": "PLANNER_RESPONSE",
            "content": format!("第 {} 轮已完成，包含目标关键字 HELM_PERF_NEEDLE_{}。", turn + 1, turn),
            "input_tokens": 800,
            "output_tokens": 220,
            "cache_read_tokens": 600,
            "created_at": ts,
        }));
        step_index += 1;
    }

    let path = logs_dir.join("transcript_full.jsonl");
    let bytes = lines.len();
    fs::write(&path, lines.as_bytes()).unwrap();
    (root.join("brain").to_string_lossy().into_owned(), bytes)
}

#[test]
fn heavy_antigravity_session_reader_benchmark() {
    clear_find_cache();
    let dir = tempfile::tempdir().unwrap();
    let conv_id = "8ce2d2a0-a708-4b0a-bc9d-73bf5040e7d8";
    let (brain_root, jsonl_bytes) = build_heavy_antigravity_fixture(dir.path(), conv_id);
    let roots = vec![brain_root];
    let control = TranscriptControl::default();

    // 1. Cold preview_bytes (exact Tauri zero-DOM IPC hot path)
    let t0 = Instant::now();
    let bytes1 = transcript::preview_bytes("antigravity", conv_id, &roots, None, &control).unwrap();
    let cold_preview_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let view: serde_json::Value = serde_json::from_slice(&bytes1).unwrap();

    let stamp = view["stamp"].as_str().unwrap().to_owned();
    let items = view["items"].as_array().unwrap();
    let turns = view["turns"].as_u64().unwrap();
    let tools = view["tools"].as_u64().unwrap();
    let failed = view["failed"].as_u64().unwrap();
    let image_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| (item["kind"] == "image").then_some(i))
        .collect();
    let diff_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| item["tool"]["change"].is_object().then_some(i))
        .collect();

    assert_eq!(turns, 73);
    assert_eq!(tools, 4761);
    assert_eq!(failed, 60);
    assert_eq!(image_indices.len(), 61);
    assert_eq!(diff_indices.len(), 520);

    // 2. Warm re-open preview_bytes (switching back to same session via Tauri IPC)
    let t1 = Instant::now();
    let bytes2 = transcript::preview_bytes("antigravity", conv_id, &roots, None, &control).unwrap();
    let warm_preview_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(bytes2.len(), bytes1.len());

    // 3. Load all 61 images via part(Image)
    let t2 = Instant::now();
    for &idx in &image_indices {
        let img = transcript::part(
            "antigravity",
            conv_id,
            &roots,
            &PartRequest {
                stamp: stamp.clone(),
                index: idx,
                field: PartField::Image,
                offset: 0,
            },
            &control,
        )
        .unwrap();
        let data_url = img["image"].as_str().unwrap();
        assert!(data_url.starts_with("data:image/png;base64,"));
    }
    let images_61_ms = t2.elapsed().as_secs_f64() * 1000.0;

    // 4. Load 10 diffs (including both write_to_file created-file and diff_block edits)
    let t3 = Instant::now();
    for &idx in diff_indices.iter().take(10) {
        let diff = transcript::part(
            "antigravity",
            conv_id,
            &roots,
            &PartRequest {
                stamp: stamp.clone(),
                index: idx,
                field: PartField::Diff,
                offset: 0,
            },
            &control,
        )
        .unwrap();
        assert!(!diff["text"].as_str().unwrap_or_default().is_empty());
    }
    let diffs_10_ms = t3.elapsed().as_secs_f64() * 1000.0;

    // 5. Facts
    let t4 = Instant::now();
    let facts = transcript::facts("antigravity", conv_id, &roots, &control).unwrap();
    let facts_ms = t4.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(facts["turns"], 73);
    assert_eq!(facts["tools"], 4761);
    assert_eq!(facts["images"], 61);

    // 6. Cold find + warm find
    let t5 = Instant::now();
    let found1 = transcript::find(
        "antigravity",
        conv_id,
        &roots,
        &FindRequest {
            stamp: stamp.clone(),
            query: "HELM_PERF_NEEDLE_72".to_owned(),
            scope: None,
            case_sensitive: false,
        },
        &control,
    )
    .unwrap();
    let cold_find_ms = t5.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(found1.total, 1);

    let t6 = Instant::now();
    let found2 = transcript::find(
        "antigravity",
        conv_id,
        &roots,
        &FindRequest {
            stamp: stamp.clone(),
            query: "HELM_PERF_NEEDLE_0".to_owned(),
            scope: None,
            case_sensitive: false,
        },
        &control,
    )
    .unwrap();
    let warm_find_ms = t6.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(found2.total, 1);

    eprintln!(
        "HEAVY_AG_BENCH jsonl_kb={:.1} cold_preview_ms={:.2} warm_preview_ms={:.2} images_61_ms={:.2} diffs_10_ms={:.2} facts_ms={:.2} cold_find_ms={:.2} warm_find_ms={:.2}",
        jsonl_bytes as f64 / 1024.0,
        cold_preview_ms,
        warm_preview_ms,
        images_61_ms,
        diffs_10_ms,
        facts_ms,
        cold_find_ms,
        warm_find_ms
    );

    clear_find_cache();
}

#[test]
fn antigravity_stream_preserves_namespaced_edits_begin_patch_and_multiroot_full_precedence() {
    clear_find_cache();
    let dir = tempfile::tempdir().unwrap();
    let conv_id = "11223344-5566-7788-99aa-bbccddeeff00";

    // Root 0 has only compact transcript.jsonl; Root 1 has higher-priority transcript_full.jsonl.
    let root0 = dir.path().join("r0");
    let root1 = dir.path().join("r1");
    let logs0 = root0.join(conv_id).join(".system_generated").join("logs");
    let logs1 = root1.join(conv_id).join(".system_generated").join("logs");
    fs::create_dir_all(&logs0).unwrap();
    fs::create_dir_all(&logs1).unwrap();

    fs::write(
        logs0.join("transcript.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "step_index": 1,
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>compact fallback only</USER_REQUEST>",
                "created_at": "2026-12-30T00:00:00Z"
            })
        ),
    )
    .unwrap();

    let patch_cmd = "apply_patch <<'EOF'\n*** Begin Patch\n*** Update File: src/patched.rs\n@@\n-old\n+new\n*** End Patch\nEOF";
    let full_rows = [
        serde_json::json!({
            "step_index": 1,
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>test namespaced edit and begin patch</USER_REQUEST>",
            "created_at": "2026-12-30T00:00:00Z"
        }),
        serde_json::json!({
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "content": "Applying edits",
            "tool_calls": [
                {
                    "name": "default_api:edit_file",
                    "args": {
                        "Path": "src/namespaced.rs",
                        "Target": "let a = 1;",
                        "Replacement": "let a = 2;"
                    }
                },
                {
                    "name": "run_command",
                    "args": {
                        "CommandLine": patch_cmd
                    }
                }
            ],
            "input_tokens": 100,
            "output_tokens": 50,
            "cache_read_tokens": 25,
            "created_at": "2026-12-30T00:00:01Z"
        }),
        serde_json::json!({
            "step_index": 3,
            "type": "GENERIC",
            "status": "DONE",
            "content": "edited",
            "created_at": "2026-12-30T00:00:02Z"
        }),
        serde_json::json!({
            "step_index": 4,
            "type": "RUN_COMMAND",
            "status": "DONE",
            "content": "patched",
            "created_at": "2026-12-30T00:00:03Z"
        }),
    ];
    let full_body = full_rows
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(logs1.join("transcript_full.jsonl"), full_body).unwrap();

    let roots = vec![
        root0.to_string_lossy().into_owned(),
        root1.to_string_lossy().into_owned(),
    ];
    let control = TranscriptControl::default();
    let view = transcript::preview("antigravity", conv_id, &roots, None, &control).unwrap();
    let items = view["items"].as_array().unwrap();
    // Must have selected root1's transcript_full.jsonl over root0's transcript.jsonl.
    assert_eq!(view["tools"], 2);
    let changed_paths: Vec<&str> = items
        .iter()
        .filter_map(|item| item["tool"]["change"]["files"].as_array())
        .flatten()
        .filter_map(|f| f["path"].as_str())
        .collect();
    assert!(
        changed_paths.contains(&"src/namespaced.rs"),
        "namespaced default_api:edit_file must preserve ChangedFile: {changed_paths:?}"
    );
    assert!(
        changed_paths.contains(&"src/patched.rs"),
        "shell *** Begin Patch must preserve ChangedFile: {changed_paths:?}"
    );
    // Verify diff retrieval on both tools.
    let stamp = view["stamp"].as_str().unwrap().to_owned();
    for (idx, item) in items.iter().enumerate() {
        if item["tool"]["change"].is_object() {
            let diff = transcript::part(
                "antigravity",
                conv_id,
                &roots,
                &PartRequest {
                    stamp: stamp.clone(),
                    index: idx,
                    field: PartField::Diff,
                    offset: 0,
                },
                &control,
            )
            .unwrap();
            assert!(!diff["text"].as_str().unwrap_or_default().is_empty());
        }
    }
    clear_find_cache();
}
