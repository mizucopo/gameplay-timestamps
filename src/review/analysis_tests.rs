//! Exercise desktop analysis with actual video timestamps and a local model fixture.
use super::{AnalysisSettings, analyze_with_settings};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    thread,
};

fn settings(api_base: &str, model: &str, directory: &Path) -> AnalysisSettings<'static> {
    AnalysisSettings {
        model: super::game::ModelOverrides {
            api_base: Some(api_base.into()),
            model: Some(model.into()),
            api_key: None,
        },
        video_tools: Default::default(),
        gpu_assist: false,
        dictionary_cache: directory.join("dictionaries"),
        search: Default::default(),
        use_ocr: false,
        ocr_reader: None,
    }
}

// Supply deterministic observations while exercising the actual post-processing
// and proof image selection, independent of the model's initial scan.
fn observed(
    video: &Path,
    output: &Path,
    settings: AnalysisSettings<'_>,
    events: Value,
) -> Result<()> {
    crate::generate(
        "敵役の検証",
        video,
        output,
        settings,
        |analyzer, video| {
            let frames = analyzer.dir.join("frames");
            fs::create_dir(&frames)?;
            ensure!(
                Command::new("ffmpeg")
                    .args(["-nostdin", "-v", "error", "-i"])
                    .arg(video.path)
                    .args(["-start_number", "0", "-q:v", "3"])
                    .arg(frames.join("%08d.jpg"))
                    .status()?
                    .success()
            );
            Ok(crate::analyze::Scan {
                events: serde_json::from_value(events)?,
                cursor_seconds: Default::default(),
                complete: true,
            })
        },
    )
    .map(|_| ())
}

fn model() -> Result<(String, thread::JoinHandle<Result<usize>>)> {
    let server = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}/v1", server.local_addr()?);
    let thread = thread::spawn(move || {
        let mut count = 0;
        loop {
            let (mut conn, _) = server.accept()?;
            let mut reader = BufReader::new(conn.try_clone()?);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let stop = line.starts_with("GET /stop ");
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line)?;
                if line.trim().is_empty() {
                    break;
                }
                if let Some((key, val)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    length = val.trim().parse()?;
                }
            }
            if stop {
                break;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            let body: Value = serde_json::from_slice(&body)?;
            let prompt = body["messages"][1]["content"][0]["text"].as_str().unwrap();
            let candidate = |s, h: &str, update: Option<usize>| json!({"start":s,"seen":s,"heading":h,"update":update});
            let regression = if prompt.contains("『先頭の検証』") {
                Some((0, 5, "依頼「灯台の配達」", "quest", "画面上の依頼を確認"))
            } else if prompt.contains("『再開の検証』") {
                Some((6, 8, "橋の修理の依頼を再開", "quest", "画面上の依頼を確認"))
            } else if prompt.contains("『地名の検証』") || prompt.contains("『早い地名の検証』")
            {
                Some((
                    2,
                    if prompt.contains("『早い地名の検証』") {
                        3
                    } else {
                        6
                    },
                    "宝石宮殿の紹介",
                    "place",
                    "画面に地名「宝石宮殿」が表示された",
                ))
            } else {
                None
            };
            let answer = if prompt.contains("原寸の1コマ") || prompt.contains("gauge_y") {
                ensure!(
                    !["炎角の鳥", "古い実", "銀の怪鳥", "蒼の騎士", "紅の騎士"]
                        .iter()
                        .any(|s| prompt.contains(s))
                );
                let url = body["messages"][1]["content"][1]["image_url"]["url"]
                    .as_str()
                    .unwrap();
                let bytes =
                    STANDARD.decode(url.strip_prefix("data:image/jpeg;base64,").unwrap())?;
                let picture = image::load_from_memory(&bytes)?.to_rgb8();
                ensure!(
                    picture.dimensions() == (96, 54),
                    "expected the original evidence image"
                );
                let [r, g, b] = picture.get_pixel(48, 27).0;
                let properties = &body["response_format"]["json_schema"]["schema"]["properties"];
                if properties.get("gauge_y").is_some() {
                    if body["model"] == "unreliable-hud-position" {
                        let (role, name) = if b > 65 && r < 55 {
                            ("other", "")
                        } else if r > 120 && (55..115).contains(&g) && b < 75 {
                            ("title", "蒼の騎士")
                        } else {
                            ("entrance", "")
                        };
                        json!({"role":role,"literal":name,"gauge_x":50,"gauge_y":50})
                    } else if g > 140 && b > 140 {
                        json!({"role":"hud","literal":"蒼の騎士","gauge_x":50,"gauge_y":18})
                    } else if r > 170 && b > 170 && g < 70 {
                        json!({"role":"title","literal":"紅の騎士","gauge_x":0,"gauge_y":0})
                    } else if r > 165 && (65..130).contains(&g) && b < 100 {
                        json!({"role":"hud","literal":"紅の騎士","gauge_x":50,"gauge_y":18})
                    } else {
                        json!({"role":"other","literal":"","gauge_x":0,"gauge_y":0})
                    }
                } else if properties.get("action").is_some() {
                    ensure!(
                        properties.get("subject").is_none(),
                        "the combat stage has a separate reading"
                    );
                    json!({"action": if g > 140 && b > 140 { "guard" } else { "ongoing" }, "actor":"player"})
                } else if r > 170 && g > 170 && b < 60 {
                    json!({"subject":"result","literal":""})
                } else if g > 90 && r < 60 && b < 60 {
                    json!({"subject":"item","literal":"風見の実"})
                } else if b > 160 && g < 50 {
                    json!({"subject":"equipment","literal":""})
                } else if g > 140 && b > 140 {
                    json!({"subject":"boss_hud","literal":"蒼の騎士"})
                } else {
                    json!({"subject":"other","literal":""})
                }
            } else if prompt.contains("『敵役の検証』") && prompt.contains("対象ID") {
                json!({"remove":[]})
            } else if prompt.contains("『敵役の検証』") && prompt.contains("新規対象") {
                json!({"events":[]})
            } else if let Some((start, seen, heading, kind, basis)) = regression {
                if prompt.contains("新規対象") {
                    let mut events = Vec::new();
                    if kind == "place" {
                        events.push(
                            json!({"start":1,"seen":1,"heading":"旧市街の紹介","kind":"place"}),
                        );
                    }
                    events.push(json!({"start":start,"seen":seen,"heading":heading,"kind":kind}));
                    json!({"events":events})
                } else if prompt.contains("スキップ可能な演出に切り替わりました")
                {
                    json!({"kind":"location","picture":"建物の全景が見える"})
                } else if prompt.contains("個々の台詞") {
                    let events = if kind == "place" {
                        vec![
                            json!({"id":0,"start":1,"heading":"旧市街の紹介","basis":"旧市街の地名が表示された"}),
                            json!({"id":1,"start":start,"heading":heading,"basis":basis}),
                        ]
                    } else {
                        vec![json!({"id":0,"start":start,"heading":heading,"basis":basis})]
                    };
                    json!({"events":events})
                } else {
                    anyhow::bail!("unexpected request: {prompt}");
                }
            } else if prompt.contains("新規対象 0〜299") {
                json!({"events":[json!({"start":9,"seen":13,"heading":"再開"}), candidate(13,"港の紹介",Some(1)),candidate(196,"依頼の導入",None)]})
            } else if prompt.contains("新規対象 300〜") {
                json!({"events":[candidate(308,"依頼名の表示",Some(3))]})
            } else if prompt.contains("個々の台詞") {
                let inputs: Vec<Value> = serde_json::from_str(prompt.lines().last().unwrap())?;
                let rows=inputs.iter().map(|input| {
                    let seen=input["seen"].as_u64().unwrap();
                    let (start,heading)=match seen {9=>(9,"プレイ再開"),13 if input["id"] == 0 => (9,"プレイ再開"),
                         13=>(13,"港の紹介"),196=>(196,"依頼の導入"),
                        308=>(308,"時計職人の依頼"), _=>panic!("unexpected proof")};
                    json!({"id":input["id"],"start":start,"heading":heading,"basis":"画面の文字を前後で照合"})
                }).collect::<Vec<_>>();
                json!({"events":rows})
            } else {
                anyhow::bail!("unexpected request: {prompt}");
            };
            if prompt.contains("対象ID") {
                ensure!(body["messages"][1]["content"].as_array().unwrap().len() == 1);
            } else {
                ensure!(
                    body["messages"][1]["content"][1]["image_url"]["url"]
                        .as_str()
                        .unwrap()
                        .starts_with("data:image/jpeg;base64,")
                );
            }
            let bytes = serde_json::to_vec(
                &json!({"choices":[{"message":{"content":answer.to_string()}}]}),
            )?;
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )?;
            conn.write_all(&bytes)?;
            count += 1;
        }
        Ok(count)
    });
    Ok((base, thread))
}

#[cfg(unix)]
#[test]
fn scene_changes_preserve_the_opening_nearby_quests_and_later_evidence() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir()?;
    let tool = |program| -> Result<_> {
        let path = tmp.path().join(format!("Selected {program}"));
        fs::write(
            &path,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.calls\"\nexec {program} \"$@\"\n"),
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        Ok(Some(path))
    };
    let video_tools = super::video::VideoTools {
        ffmpeg: tool("ffmpeg")?,
        ffprobe: tool("ffprobe")?,
    };
    let (base, server) = model()?;
    let palace_scene = "drawbox=color=0xc8c8c8:t=fill,drawbox=color=0x646464:t=fill:enable='eq(t,2)',drawbox=color=0x303030:t=fill:enable='eq(t,3)',drawbox=color=0xa0a0a0:t=fill:enable='between(t,4,5)',drawbox=color=blue:t=fill:enable='gte(t,6)'";
    let palace_headings = "0:00 動画開始\n0:01 旧市街の紹介\n0:02 宝石宮殿の紹介\n";
    for (game, filter, expected) in [
        (
            "先頭の検証",
            "drawbox=color=blue:t=fill:enable='gte(t,4)'",
            "0:00 動画開始\n0:04 依頼「灯台の配達」\n",
        ),
        (
            "再開の検証",
            "drawbox=color=blue:t=fill:enable='lte(t,2)',drawbox=color=black:t=fill:enable='between(t,3,4)',drawbox=color=green:t=fill:enable='gte(t,5)'",
            "0:00 動画開始\n0:05 プレイ再開\n0:06 橋の修理の依頼を再開\n",
        ),
        ("地名の検証", palace_scene, palace_headings),
        ("早い地名の検証", palace_scene, palace_headings),
    ] {
        let video = tmp.path().join(format!("{game}.mp4"));
        ensure!(
            Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=red:s=64x48:r=1:d=13",
                    "-vf",
                    filter,
                    "-an",
                    "-c:v",
                    "mpeg4"
                ])
                .arg(&video)
                .status()?
                .success()
        );
        let out = tmp.path().join(game);
        let ocr = |jpeg: &[u8]| -> Result<String> {
            let [r, g, b] = crate::ocr::average_color(jpeg)?;
            Ok(match game {
                "先頭の検証" if b > 120 => {
                    "依頼名：灯台の配達\n依頼人：館長\n報酬：金貨\n達成条件：古地図を届ける"
                }
                "再開の検証" if b > 120 => "ロード スロット",
                "再開の検証" if g > 85 => "橋の修理の依頼を再開",
                "地名の検証" | "早い地名の検証" => match (r, g, b) {
                    (186.., 186.., _) => "旧市街\nマップ",
                    (141..=179, 141..=179, _) => "スキップ",
                    (36..=64, 36..=64, _) | (..=79, _, 151..) => "宝石宮殿",
                    _ => "",
                },
                _ => "",
            }
            .into())
        };
        let settings = AnalysisSettings {
            use_ocr: true,
            ocr_reader: Some(&ocr),
            video_tools: video_tools.clone(),
            ..settings(&base, "fixture", tmp.path())
        };
        let (detections, _) = analyze_with_settings(game, &video, &out, settings)?;
        let displayed: Vec<_> = detections
            .iter()
            .map(|detection| format!("{} {}\n", crate::clock(detection.start), detection.heading))
            .collect();
        assert_eq!(displayed.concat(), expected);
        assert_eq!(fs::read_to_string(out.join("timestamps.txt"))?, expected);
        if game.ends_with("地名の検証") {
            let seen = if game == "早い地名の検証" {
                3
            } else {
                6
            };
            let data = fs::read_to_string(out.join("evidence.jsonl"))?;
            let old_town: Value = serde_json::from_str(data.lines().nth(1).unwrap())?;
            assert_eq!(old_town["start"], 1);
            assert_eq!(old_town["seen"], 1);
            assert_eq!(old_town["evidence_image"], "frames/00000001.jpg");
            let place: Value = serde_json::from_str(data.lines().nth(2).unwrap())?;
            assert_eq!(place["start_image"], "frames/00000002.jpg");
            assert_eq!(place["seen"], seen);
            assert_eq!(place["evidence_image"], format!("frames/{seen:08}.jpg"));
            assert!(place["ocr"].as_str().unwrap().contains("宝石宮殿"));
        }
    }
    let ffmpeg_calls = fs::read_to_string(tmp.path().join("Selected ffmpeg.calls"))?;
    assert!(ffmpeg_calls.contains("-f mpjpeg"));
    assert!(ffmpeg_calls.contains("-frame_pts 1"));
    let ffprobe_calls = fs::read_to_string(tmp.path().join("Selected ffprobe.calls"))?;
    assert!(ffprobe_calls.contains("-select_streams V:0"));
    assert!(ffprobe_calls.contains("-show_entries stream=index"));
    let mut stop =
        std::net::TcpStream::connect(base.trim_start_matches("http://").trim_end_matches("/v1"))?;
    stop.write_all(b"GET /stop HTTP/1.1\r\n\r\n")?;
    server.join().unwrap()?;
    Ok(())
}

#[test]
fn identical_inference_is_reused_within_one_analysis() -> Result<()> {
    let cache = tempfile::tempdir()?;
    let (base, server) = model()?;
    let model = settings(&base, "test", cache.path())
        .model
        .connect(Some(cache.path()), std::time::Duration::from_secs(5))?;
    let infer = || model.infer::<Value>("新規対象 0〜299", b"same image");
    let first = infer()?;
    assert_eq!(first["events"][0]["heading"], "再開");
    assert_eq!(infer()?, first);
    let mut stop =
        std::net::TcpStream::connect(base.trim_start_matches("http://").trim_end_matches("/v1"))?;
    stop.write_all(b"GET /stop HTTP/1.1\r\n\r\n")?;
    assert_eq!(server.join().unwrap()?, 1);
    Ok(())
}

#[test]
fn silent_recording_keeps_distinct_starts_and_links_later_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let video = tmp.path().join("録画.mp4");
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=64x48:r=1:d=312",
            "-an",
            "-c:v",
            "mpeg4",
        ])
        .arg(&video);
    ensure!(ffmpeg.status()?.success());
    let (base, server) = model()?;
    for name in ["first", "second"] {
        let out = tmp.path().join(name);
        let settings = settings(&base, "test", tmp.path());
        analyze_with_settings("サンプル", &video, &out, settings)?;
        assert_eq!(
            fs::read_to_string(out.join("timestamps.txt"))?,
            "0:00 動画開始\n0:09 プレイ再開\n0:13 港の紹介\n3:16 時計職人の依頼\n"
        );
        let rows = fs::read_to_string(out.join("evidence.jsonl"))?
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<Vec<Value>>>()?;
        assert_eq!(rows[3]["start"], 196);
        assert_eq!(rows[3]["seen"], 308);
        for row in rows {
            for key in ["start_image", "evidence_image"] {
                assert!(out.join(row[key].as_str().unwrap()).is_file());
            }
        }
    }
    let mut stop =
        std::net::TcpStream::connect(base.trim_start_matches("http://").trim_end_matches("/v1"))?;
    stop.write_all(b"GET /stop HTTP/1.1\r\n\r\n")?;
    // Each run opens its own response cache and performs all four requests.
    assert_eq!(server.join().unwrap()?, 8);
    Ok(())
}

#[test]
fn enemy_guesses_are_checked_at_their_original_frame_before_publication() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let video = tmp.path().join("scene.mp4");
    let filter = [
        "drawbox=color=green:t=fill:enable='between(t,2,3)'",
        "drawbox=color=blue:t=fill:enable='eq(t,4)'",
        "drawbox=color=cyan:t=fill:enable='between(t,5,10)'",
        "drawbox=x=4:y=4:w=10:h=10:color=white:t=fill:enable='eq(t,2)'",
        "drawbox=color=magenta:t=fill:enable='eq(t,11)'",
        "drawbox=color=black:t=fill:enable='gte(t,12)'",
        "drawbox=color=0xeb6342:t=fill:enable='between(t,13,14)+between(t,18,19)+gte(t,150)'",
        "drawbox=color=yellow:t=fill:enable='eq(t,8)+eq(t,30)'",
        "drawbox=x=18:y=9:w=60:h=2:color=white:t=fill:enable='between(t,5,10)+between(t,13,14)+between(t,18,19)+eq(t,30)+gte(t,150)'",
        "drawbox=x=6:y=42:w=8:h=5:color=blue:t=fill:enable='eq(t,6)+eq(t,10)+eq(t,14)+eq(t,19)+eq(t,151)'",
    ].join(",");
    ensure!(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=96x54:r=1:d=152",
                "-vf",
                &filter,
                "-an",
                "-c:v",
                "mpeg4"
            ])
            .arg(&video)
            .status()?
            .success()
    );
    let (base, server) = model()?;
    let event = |start, seen, heading: &str, basis: &str, ocr: &str| {
        json!({
            "start":start,"seen":seen,"heading":heading,"basis":basis,"ocr":ocr,
            "start_image":format!("frames/{start:08}.jpg"),"evidence_image":format!("frames/{seen:08}.jpg")
        })
    };
    let tracked = |sec, name: &str| {
        let mut e = event(
            sec,
            sec,
            &format!("{name}戦開始"),
            "2フレームの敵名と体力ゲージ",
            &format!("{sec} {name}"),
        );
        e["screen_label"] = json!(name);
        e
    };
    let original = json!([
        event(0, 0, "動画開始", "録画の先頭", ""),
        event(0, 4, "ボス「炎角の鳥」登場", "翼を広げたような赤い衣装", ""),
        event(0, 4, "炎角の鳥を撃破", "大きな装飾が消えた", ""),
        event(1, 3, "「古い実」との戦闘開始", "大きな影が映る", ""),
        event(
            1,
            3,
            "依頼「古塔」進行中にボス「古い実」が出現",
            "大きな影が映る",
            ""
        ),
        event(
            1,
            3,
            "探索中の敵遭遇",
            "敵の名前「古い実」が出て戦い始める",
            ""
        ),
        event(
            3,
            3,
            "風見の実を入手",
            "画面にアイテム取得表示",
            "3 風見の実×3"
        ),
        event(3, 3, "石碑の発見", "石碑に文字が刻まれている", ""),
        event(
            5,
            6,
            "ボス「蒼の騎士」の攻撃をガード成功",
            "敵の名前と攻撃・防御が見える",
            "6 敵名：蒼の騎士"
        ),
        // Persisted events can be ordered by introduction, even when a
        // rematch accidentally points to the guard in the previous battle.
        event(
            5,
            9,
            "ボス「蒼の騎士」の攻撃をガード成功",
            "再戦の攻防",
            "9 敵名：蒼の騎士"
        ),
        event(8, 8, "敵との戦闘に敗北", "結果画面の表示", "8 DEFEAT"),
        tracked(5, "蒼の騎士"),
        tracked(6, "蒼の騎士"),
        tracked(7, "銀の怪鳥"),
        tracked(9, "蒼の騎士"),
        tracked(11, "紅の騎士"),
        tracked(18, "紅の騎士"),
        // The actual loss at 30 is absent from the observations. The second
        // red opponent appears two minutes later with the same name and HUD.
        tracked(150, "紅の騎士"),
        event(7, 7, "白角のうさぎを倒す", "画面上の目的欄", ""),
        event(
            7,
            7,
            "依頼「探索中に敵と遭遇」を受注",
            "新しい依頼が表示",
            ""
        ),
        event(
            7,
            7,
            "衛兵と敵との戦闘について話す",
            "会話欄に話者と台詞を表示",
            ""
        ),
    ]);
    let path = tmp.path().join("corrected");
    observed(
        &video,
        &path,
        settings(&base, "fixture", tmp.path()),
        original,
    )?;
    assert_eq!(
        fs::read_to_string(path.join("timestamps.txt"))?,
        "0:00 動画開始\n0:03 風見の実を入手\n0:03 石碑の発見\n0:04 装備のクローズアップ\n0:05 ボス「蒼の騎士」の攻撃をガード成功\n0:05 蒼の騎士戦開始\n0:07 白角のうさぎを倒す\n0:07 依頼「探索中に敵と遭遇」を受注\n0:07 衛兵と敵との戦闘について話す\n0:08 戦闘に敗北\n0:09 ボス「蒼の騎士」の攻撃をガード成功\n0:09 蒼の騎士戦開始\n0:11 紅の騎士戦開始\n2:30 紅の騎士戦開始\n"
    );
    let raw = fs::read_to_string(path.join("evidence.jsonl"))?;
    assert!(!raw.contains("炎角の鳥") && !raw.contains("古い実"));
    let rows = raw
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(rows[3]["start_image"], rows[3]["evidence_image"]);
    assert_eq!(rows[3]["seen"], 4);
    assert_eq!(rows[4]["start_image"], "frames/00000005.jpg");
    assert_eq!(rows[4]["evidence_image"], "frames/00000006.jpg");
    let intro = &rows[rows.len() - 2];
    assert_eq!(intro["start_image"], "frames/00000011.jpg");
    assert_eq!(intro["evidence_image"], "frames/00000013.jpg");
    assert_eq!(intro["seen"], 13);
    assert_eq!(rows.last().unwrap()["start_image"], "frames/00000150.jpg");
    let mut stop =
        std::net::TcpStream::connect(base.trim_start_matches("http://").trim_end_matches("/v1"))?;
    stop.write_all(b"GET /stop HTTP/1.1\r\n\r\n")?;
    // Native HUD reads for repeated candidates are reused within this run.
    let calls = server.join().unwrap()?;
    assert!((10..=42).contains(&calls), "{calls} model calls");
    Ok(())
}

#[test]
fn native_enemy_name_must_be_attached_to_a_stable_meter_even_with_a_wrong_model_position()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let video = tmp.path().join("hud.mp4");
    // The speaker's divider deliberately has the same geometry as the enemy HP.
    // The model mistakes the named inventory entry for a boss title.
    let filter = [
        "drawbox=color=0x203870:t=fill:enable='between(t,2,3)'",
        "drawbox=color=0x945b30:t=fill:enable='between(t,5,6)'",
        "drawbox=color=0x4a7450:t=fill:enable='eq(t,9)+eq(t,24)+eq(t,31)'",
        "drawbox=color=gray:t=fill:enable='between(t,26,27)'",
        "drawbox=color=0xcdace8:t=fill:enable='between(t,33,34)'",
        "drawbox=x=16:y=38:w=64:h=2:color=white:t=fill:enable='between(t,2,3)'",
        "drawbox=x=24:y=36:w=4:h=3:color=lime:t=fill:enable='between(t,2,3)'",
        "drawbox=x=34:y=36:w=4:h=3:color=lime:t=fill:enable='between(t,2,3)'",
        "drawbox=x=16:y=11:w=64:h=2:color=white:t=fill:enable='between(t,7,8)+between(t,19,20)+between(t,22,23)+between(t,28,29)+gte(t,35)'",
        "drawbox=x=41:y=9:w=4:h=3:color=lime:t=fill:enable='between(t,7,8)+between(t,19,20)+between(t,22,23)+between(t,28,29)+gte(t,35)'",
        "drawbox=x=52:y=9:w=4:h=3:color=lime:t=fill:enable='between(t,7,8)+between(t,19,20)+between(t,22,23)+between(t,28,29)+gte(t,35)'",
        "drawbox=x=85:y=45:w=5:h=6:color=red:t=fill:enable='eq(t,3)+eq(t,8)+eq(t,20)+eq(t,23)+eq(t,29)+eq(t,36)'",
    ]
    .join(",");
    ensure!(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=96x54:r=1:d=37",
                "-vf",
                &filter,
                "-c:v",
                "mpeg4"
            ])
            .arg(&video)
            .status()?
            .success()
    );
    let ocr = |jpeg: &[u8]| -> Result<String> {
        let data = image::load_from_memory(jpeg)?.into_rgb8();
        let mut lines = Vec::new();
        if data
            .pixels()
            .filter(|p| {
                p[1] > 100 && p[1].saturating_sub(p[0]) > 40 && p[1].saturating_sub(p[2]) > 40
            })
            .count()
            >= 19
        {
            lines.push("蒼の騎士");
        }
        let [r, g, b] = data.get_pixel(0, 0).0;
        match (r, g, b) {
            (121.., 56..=114, ..=74) => lines.push("人物図鑑　所持品\n蒼の騎士"),
            (56..=94, 97..=134, ..=104) => lines.push("逃走成功"),
            (186..=224, 151..=194, 211..) => lines.push("戦闘開始！"),
            _ => (),
        }
        Ok(lines.join("\n"))
    };
    let (base, server) = model()?;
    let settings = AnalysisSettings {
        use_ocr: true,
        ocr_reader: Some(&ocr),
        ..settings(&base, "unreliable-hud-position", tmp.path())
    };
    let mut events = vec![
        json!({"start":0,"seen":0,"heading":"動画開始","basis":"録画の先頭","ocr":"","start_image":"frames/00000000.jpg","evidence_image":"frames/00000000.jpg"}),
    ];
    for (start, seen) in [
        (2, 2),
        (5, 5),
        (5, 7),
        (19, 19),
        (22, 22),
        (26, 28),
        (33, 35),
    ] {
        events.push(json!({"start":start,"seen":seen,"heading":"蒼の騎士戦開始","basis":"敵名・体力ゲージを照合","ocr":format!("{seen} 蒼の騎士"),"screen_label":"蒼の騎士","start_image":format!("frames/{start:08}.jpg"),"evidence_image":format!("frames/{seen:08}.jpg")}));
    }
    observed(
        &video,
        &tmp.path().join("checked"),
        settings,
        Value::Array(events),
    )?;
    assert_eq!(
        fs::read_to_string(tmp.path().join("checked/timestamps.txt"))?,
        "0:00 動画開始\n0:07 蒼の騎士戦開始\n0:19 蒼の騎士戦開始\n0:26 蒼の騎士戦開始\n0:33 蒼の騎士戦開始\n"
    );
    let evidence = fs::read_to_string(tmp.path().join("checked/evidence.jsonl"))?;
    let rows = evidence
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    for (row, (start, seen)) in rows
        .iter()
        .zip([(0, 0), (7, 7), (19, 19), (26, 28), (33, 35)])
    {
        assert_eq!(row["start_image"], format!("frames/{start:08}.jpg"));
        assert_eq!(row["evidence_image"], format!("frames/{seen:08}.jpg"));
        assert_eq!(row["seen"], seen);
    }
    let mut stop =
        std::net::TcpStream::connect(base.trim_start_matches("http://").trim_end_matches("/v1"))?;
    stop.write_all(b"GET /stop HTTP/1.1\r\n\r\n")?;
    server.join().unwrap()?;
    Ok(())
}

// Opt-in comparison on a host with a working hardware decoder. Use a synthetic
// 60-second recording (see docs/background-features.md), never a live model.
#[test]
#[ignore = "requires a local 4K GPU test recording and hardware acceleration"]
fn gpu_recording_matches_every_cpu_frame_and_analysis_result() -> Result<()> {
    use crate::media::{VideoSource, gpu, scan};
    use std::time::Instant;

    let path = std::path::PathBuf::from(std::env::var("GAMEPLAY_GPU_TEST_VIDEO")?);
    let video = VideoSource::from_path(&path);
    let collect = |source| {
        let mut frames = Vec::new();
        scan(source, crate::SCAN_STEP, |frame| {
            frames.push((frame.second, frame.jpeg));
            Ok(())
        })?;
        Ok::<_, anyhow::Error>(frames)
    };
    let start = Instant::now();
    let cpu = collect(video)?;
    let cpu_elapsed = start.elapsed();
    eprintln!("CPU: {cpu_elapsed:?}, {} frames", cpu.len());
    let start = Instant::now();
    let (frames, detail) = gpu::prepare(video, true)?;
    ensure!(frames.is_some(), "{detail}");
    let actual = collect(VideoSource {
        staged: frames.as_ref(),
        ..video
    })?;
    let gpu_elapsed = start.elapsed();
    eprintln!("{detail} including trials and staging: {gpu_elapsed:?}");
    ensure!(actual == cpu, "frame times or JPEGs differ");

    let (base, server) = model()?;
    let dir = tempfile::tempdir()?;
    for enabled in [false, true] {
        let mut config = settings(&base, "fixture", dir.path());
        config.gpu_assist = enabled;
        let out = dir.path().join(if enabled { "gpu" } else { "cpu" });
        let (_, mode) = analyze_with_settings("先頭の検証", &path, &out, config)?;
        ensure!(
            mode.starts_with(if enabled { "GPU" } else { "CPU" }),
            "{mode}"
        );
    }
    let mut stop =
        std::net::TcpStream::connect(base.trim_start_matches("http://").trim_end_matches("/v1"))?;
    stop.write_all(b"GET /stop HTTP/1.1\r\n\r\n")?;
    server.join().unwrap()?;
    for file in ["timestamps.txt", "evidence.jsonl"] {
        assert_eq!(
            fs::read(dir.path().join("cpu").join(file))?,
            fs::read(dir.path().join("gpu").join(file))?
        );
    }
    ensure!(
        gpu_elapsed < cpu_elapsed,
        "試行込みでは CPU の方が高速でした"
    );
    Ok(())
}
