//! capture.rs tests: the ffmpeg argv, FPS, monitors, pipelines.
use super::*;

#[test]
fn smooth_raises_rate_and_level() {
    let n = Negotiated::new(1920, 1080, 30, "high", "4.0", "AAC", 19000);
    let s = smooth(&n, 60);
    assert_eq!((s.fps, s.level.as_str(), s.width), (60, "4.2", 1920));
    let n = Negotiated::new(1280, 720, 30, "high", "3.1", "AAC", 19000);
    assert_eq!((smooth(&n, 60).fps, smooth(&n, 60).level.as_str()), (60, "3.2"));
    let n = Negotiated::new(1280, 720, 30, "high", "4.0", "AAC", 19000);
    assert_eq!(smooth(&n, 60).level, "4.0", "never lowered");
    let n = Negotiated::new(1280, 720, 60, "high", "3.2", "AAC", 19000);
    assert_eq!(smooth(&n, 60), n);
    assert_eq!(parse_fps(""), Ok(None));
    assert_eq!(parse_fps("tv"), Ok(None));
    assert_eq!(parse_fps(" 60"), Ok(Some(60)));
    assert_eq!(parse_fps("120"), Err("FPS must be tv or 60 (got '120')".into()));
}

fn neg(w: u32, h: u32, fps: u32, profile: &str) -> Negotiated {
    Negotiated::new(w, h, fps, profile, "4.0", "AAC", 19000)
}

fn at<'a>(cmd: &'a [String], flag: &str) -> &'a str {
    &cmd[cmd.iter().position(|a| a == flag).unwrap() + 1]
}

#[test]
fn the_feeder_gets_the_fd_and_feeds_ffmpeg() {
    use std::os::fd::AsRawFd;
    let dir = tempfile::tempdir().unwrap();
    let held = std::fs::File::open("/dev/null").unwrap(); // O_CLOEXEC, like the portal's fd
    let fd = held.as_raw_fd();
    let out = dir.path().join("out");
    let sh = |c: String| vec!["sh".to_string(), "-c".into(), c];
    // FreeBSD has neither /proc nor /dev/fd/N, and its sh knows no descriptor above 9
    let there =
        if cfg!(target_os = "freebsd") { format!("bash -c ': <&{fd}'") } else { format!("test -e /proc/self/fd/{fd}") };
    let gst = sh(format!("{there} && echo fd-ok || echo fd-missing"));
    let ff = sh(format!("cat > {}", out.display()));
    let mut p = start(&ff, ":0", &crate::Env::new(), Some((&gst, fd))).unwrap();
    assert_eq!(p.procs.len(), 2);
    assert!(p.ffmpeg().wait().unwrap().success());
    p.terminate(Duration::from_secs(1));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "fd-ok\n");
    let mut solo = start(&sh("exit 3".into()), ":0", &crate::Env::new(), None).unwrap();
    assert_eq!(solo.procs.len(), 1);
    assert_eq!(solo.ffmpeg().wait().unwrap().code(), Some(3));
}

#[test]
fn dropping_a_pipeline_stops_its_processes() {
    let sleep = vec!["sleep".to_string(), "30".into()];
    let p = start(&sleep, ":0", &crate::Env::new(), Some((&sleep, -1))).unwrap();
    let pids: Vec<_> = p.procs.iter().map(|c| c.id() as libc::pid_t).collect();
    drop(p);
    for pid in pids {
        // SAFETY: signal 0 only asks whether the process is there
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "{pid} still runs");
    }
}

fn idx(cmd: &[String], flag: &str) -> usize {
    cmd.iter().position(|a| a == flag).unwrap()
}

fn opts(encoder: &str) -> Opts {
    Opts { encoder: encoder.into(), ..Opts::default() }
}

const XRANDR: &str =
    "Monitors: 2\n 0: +*eDP-1 1920/344x1200/215+0+0  eDP-1\n 1: +HDMI-1 2560/597x1440/336+1920+0  HDMI-1\n";

#[test]
fn test_rtp_output_and_profile() {
    let o = Opts { monitor: Some("m.monitor".into()), ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "baseline"), Some("192.168.49.2"), Some(22222), &o);
    assert_eq!(cmd.last().unwrap(), "rtp://192.168.49.2:19000?localport=22222&pkt_size=1328&buffer_size=65536");
    assert_eq!(at(&cmd, "-profile:v"), "baseline");
    assert!(cmd.iter().any(|a| a == "pulse"));
    assert!(!cmd.iter().any(|a| a == "-itsoffset"));
    assert_eq!(at(&cmd, "-g"), "60"); // the backstop; a keyframe is due every second of time, however few pictures
    assert_eq!(
        at(&cmd, "-force_key_frames"),
        "expr:if(isnan(prev_forced_t),1,gte(t,prev_forced_t+if(eq(n_forced,1),0.5,1)))"
    );
    assert_eq!(at(&cmd, "-af"), "aresample=async=1:first_pts=0");
    // sound earlier: the picture is stamped later (the sound cannot be stamped before it was recorded)
    let early = Opts { audio_delay_ms: -250, ..o.clone() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &early);
    assert!(at(&cmd, "-vf").starts_with("setpts=PTS+0.250/TB,scale="), "{}", at(&cmd, "-vf"));
    assert_eq!(at(&cmd, "-af"), "aresample=async=1:first_pts=0");
    // sound later: shifted after aresample, whose first_pts=0 undid -itsoffset
    let later = Opts { audio_delay_ms: 150, ..o };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &later);
    assert_eq!(at(&cmd, "-af"), "aresample=async=1:first_pts=0,asetpts=PTS+0.150/TB");
    // as many frames as it takes for the sound to begin after the picture, whatever AUDIO_DELAY is, if ffmpeg can do it
    let left_out = |monitor: Option<&str>, ms: i32, drops_sound: bool, audio: &str| {
        let mut n = neg(1920, 1080, 30, "high");
        n.audio = audio.into();
        let o = Opts { monitor: monitor.map(Into::into), audio_delay_ms: ms, drops_sound, ..Opts::default() };
        let cmd = build_cmd(&n, Some("192.168.49.2"), Some(22222), &o);
        cmd.iter().position(|a| a == "tee").map(|i| cmd[i + 1].clone())
    };
    let dropped = |ms: i32, drops_sound: bool, audio: &str| left_out(Some("m.monitor"), ms, drops_sound, audio);
    for (ms, frames) in [(0, 9), (-200, 19), (150, 2)] {
        let ts = r"mpegts_transport_stream_id=19271\\:mpegts_pmt_start_pid=256";
        let bsf = format!("mpegts_muxer_options={ts}:bsfs/a=noise=drop=not(floor(n/{frames}))");
        let out = format!("[f=rtp_mpegts:{bsf}:max_interleave_delta=1:max_delay=0:flush_packets=1]rtp://192.168.49.2:");
        assert!(dropped(ms, true, "AAC").unwrap().starts_with(&out));
    }
    assert_eq!([dropped(200, true, "AAC"), dropped(0, false, "AAC"), dropped(0, true, "LPCM")], [None, None, None]);
    assert_eq!(left_out(None, 0, true, "AAC"), None); // no sound at all
    assert!(!at(&cmd, "-vf").contains("setpts"));
    assert!(!cmd.iter().any(|a| a == "-itsoffset"));
}

#[test]
fn test_display_with_screen_suffix() {
    let o = Opts { display: ":0.0".into(), ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &o);
    assert_eq!(cmd[idx(&cmd, "x11grab") + 6], ":0.0+0,0");
}

#[test]
fn test_vaapi_uploads_frames_to_gpu() {
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &opts("h264_vaapi"));
    assert!(idx(&cmd, "-vaapi_device") < idx(&cmd, "-i"));
    assert!(at(&cmd, "-vf").ends_with("format=nv12,hwupload"));
    assert_eq!(at(&cmd, "-bufsize"), "1M");
    assert_eq!(at(&cmd, "-async_depth"), "1");
    assert!(!cmd.iter().any(|a| a == "-max_interleave_delta"), "a cap below the audio lag crashes the rtp muxer");
}

#[test]
fn vaapi_cqp_when_the_driver_has_no_cbr() {
    let o = Opts { rc: RateControl::Cqp, ..opts("h264_vaapi") };
    let cmd = build_cmd(&neg(1280, 720, 30, "high"), Some("192.168.49.2"), Some(1), &o);
    assert_eq!(at(&cmd, "-rc_mode"), "CQP");
    assert_eq!(at(&cmd, "-qp"), "23");
    assert!(!cmd.iter().any(|a| a == "-bufsize"), "CQP has no VBV buffer");
}

#[test]
fn encoder_choice_falls_back_when_cbr_fails() {
    let fail = |msg: &str| Probe { ok: false, error: msg.into() };
    let ok = Probe { ok: true, error: String::new() };
    let one = [VAAPI_DEVICE.to_string()];
    let cbr = choose_encoder("h264_vaapi", &one, |enc, rc, _| {
        assert_eq!(enc, "h264_vaapi");
        assert_eq!(rc, RateControl::Cbr);
        ok.clone()
    })
    .unwrap();
    assert_eq!(cbr.label(), "h264_vaapi CBR");
    assert!(cbr.note.is_none());
    let mut calls = Vec::new();
    let cqp = choose_encoder("h264_vaapi", &one, |enc, rc, _| {
        calls.push((enc.to_string(), rc));
        if rc == RateControl::Cbr {
            fail("Driver does not support CBR RC mode (supported modes: CQP)")
        } else {
            ok.clone()
        }
    })
    .unwrap();
    assert_eq!(cqp.rc, RateControl::Cqp);
    let note = cqp.note.expect("CBR failure is reported");
    assert!(note.contains("intel-media-driver") && note.contains("intel-media-va-driver-non-free"), "{note}");
    assert!(note.contains("CQP"), "{note}");
    let soft = choose_encoder("auto", &one, |enc, rc, _| {
        if enc == "h264_nvenc" {
            return fail("no nvenc");
        }
        if enc == "h264_vaapi" {
            return fail(if rc == RateControl::Cbr { "no CBR" } else { "no device" });
        }
        if enc == "libx264" {
            return ok.clone();
        }
        fail("no")
    })
    .unwrap();
    assert_eq!(soft.name, "libx264");
    assert!(soft.note.as_deref().unwrap().contains("Using libx264."), "{:?}", soft.note);
    assert_eq!(choose_encoder("libx264", &one, |_, _, _| fail("not called")).unwrap().name, "libx264");
    let _ = calls;
}

#[test]
fn unknown_encoder_names_are_refused() {
    let works = |_: &str, _: RateControl, _: &str| Probe { ok: true, error: String::new() };
    for name in ENCODERS {
        assert_eq!(choose_encoder(name, &[], works).unwrap().name, name);
    }
    assert_eq!(choose_encoder("", &[], works), choose_encoder("auto", &[], works));
    // these used to run libx264 and be reported as the encoder
    for name in ["banana", "nvenc", "vaapi", "x264", "H264_NVENC"] {
        let err = choose_encoder(name, &[], works).unwrap_err();
        assert_eq!(
            err,
            format!("ENCODER must be auto or one of h264_nvenc, h264_vaapi, libx264, libopenh264 (got '{name}')")
        );
    }
}

#[test]
fn video_input_queue_is_two_frames() {
    let cmd = build_cmd(&neg(1280, 720, 30, "high"), Some("1.2.3.4"), Some(1), &Opts::default());
    assert_eq!(at(&cmd, "-thread_queue_size"), "2");
    assert!(idx(&cmd, "-thread_queue_size") < idx(&cmd, "x11grab"));
    assert_eq!(at(&cmd, "-probesize"), "32");
}

#[test]
fn test_vaapi_profile_and_level_spelling() {
    let mut n = neg(1920, 1080, 30, "baseline");
    let cmd = build_cmd(&n, Some("192.168.49.2"), Some(22222), &opts("h264_vaapi"));
    assert_eq!(at(&cmd, "-profile:v"), "constrained_baseline");
    assert_eq!(at(&cmd, "-level"), "40");
    n.level = "4.2".into();
    assert_eq!(at(&build_cmd(&n, Some("x"), Some(1), &opts("h264_vaapi")), "-level"), "42");
}

#[test]
fn test_openh264_for_fedora_ffmpeg_free() {
    let o = Opts { bitrate: "6M".into(), ..opts("libopenh264") };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &o);
    assert_eq!(at(&cmd, "-c:v"), "libopenh264");
    assert_eq!(at(&cmd, "-profile:v"), "constrained_baseline");
    assert!(!cmd.iter().any(|a| a == "-level" || a == "-preset"));
    assert_eq!(at(&cmd, "-b:v"), "6M");
    assert_eq!(ENCODERS[3], "libopenh264"); // last resort: libx264 is better when present
}

#[test]
fn test_file_output_for_selftest() {
    let o = Opts { out: Some("/tmp/x.ts".into()), seconds: Some(5), ..Opts::default() };
    let cmd = build_cmd(&neg(1280, 720, 30, "high"), None, None, &o);
    assert_eq!(&cmd[idx(&cmd, "-t")..], ["-t", "5", "-y", "-f", "mpegts", "/tmp/x.ts"]);
    assert!(!cmd.iter().any(|a| a == "rtp_mpegts"));
}

#[test]
fn test_raw_stdin_input_for_wayland() {
    let o = Opts { source: "raw".into(), ..Opts::default() };
    let cmd = build_cmd(&neg(1280, 720, 60, "high"), Some("192.168.49.2"), Some(22222), &o);
    assert!(!cmd.iter().any(|a| a == "x11grab"));
    let i = idx(&cmd, "rawvideo");
    let want = ["rawvideo", "-pix_fmt", "yuv420p", "-video_size", "1280x720", "-framerate", "60", "-i", "pipe:0"];
    assert_eq!(&cmd[i..i + 9], want);
    // frames arrive as the screen updates: stamped on arrival
    assert_eq!(cmd[i - 3..i], ["-use_wallclock_as_timestamps", "1", "-f"]);
    // already exactly 1280x720 from GStreamer: no second scale
    assert!(!cmd.iter().any(|a| a == "-vf"));
    let timed = Opts { source: "raw".into(), timing: true, ..Opts::default() };
    let cmd = build_cmd(&neg(1280, 720, 60, "high"), Some("192.168.49.2"), Some(22222), &timed);
    assert_eq!(at(&cmd, "-loglevel"), "info");
    assert!(cmd.iter().any(|a| a == "-debug_ts"));
    let x11 = build_cmd(&neg(1280, 720, 60, "high"), Some("192.168.49.2"), Some(22222), &Opts::default());
    assert!(!x11.iter().any(|a| a == "-use_wallclock_as_timestamps"));
}

#[test]
fn ffmpeg_makes_no_copies_of_the_screen() {
    // at a constant rate it fills the time in which the link took nothing, and the TV falls behind
    for source in ["raw", "x11"] {
        let o = Opts { source: source.into(), ..Opts::default() };
        let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &o);
        assert_eq!(at(&cmd, "-fps_mode:v"), "vfr", "{source}");
        assert!(!cmd.iter().any(|a| a == "-r:v"), "ffmpeg refuses a rate together with vfr");
    }
}

#[test]
fn test_old_ffmpeg_uses_vsync_not_fps_mode() {
    let o = Opts { source: "raw".into(), old_ffmpeg: true, ..Opts::default() };
    let cmd = build_cmd(&neg(1280, 720, 60, "high"), Some("192.168.49.2"), Some(22222), &o);
    assert!(!cmd.iter().any(|a| a.starts_with("-fps_mode")), "ffmpeg before 5.1 rejects -fps_mode");
    assert_eq!(at(&cmd, "-vsync"), "vfr");
}

#[test]
fn test_help_option_lookup() {
    let help = "Global options (affect whole program instead of just one file:\n\
                -vsync <int>        set video sync method globally\n\
                -fps_mode[:<stream_spec>]  set framerate mode for matching video streams\n\
                -fpsmax <float>     max fps\n";
    assert!(help_has_option(help, "fps_mode"));
    assert!(!help_has_option("-vsync <int>\n-fpsmax <float>\n", "fps_mode"));
    assert!(!help_has_option("  -x  mentions -fps_mode in prose\n", "fps_mode"));
}

#[test]
fn test_sound_in_small_fragments() {
    let o = Opts { monitor: Some("rokast.monitor".into()), ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &o);
    assert_eq!(at(&cmd, "-fragment_size"), "1920");
    assert!(idx(&cmd, "-fragment_size") < idx(&cmd, "pulse"));
}

#[test]
fn test_parse() {
    let m = parse_monitors(XRANDR);
    assert_eq!(m.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["eDP-1", "HDMI-1"]);
    let want = Monitor { name: "HDMI-1".into(), width: 2560, height: 1440, x: 1920, y: 0, primary: false };
    assert_eq!(m[1], want);
    assert!(m[0].primary);
}

#[test]
fn test_geometry_choice() {
    let name = |s: &str, n: &str| monitor_geometry(s, n).unwrap().unwrap().name;
    assert_eq!(name(XRANDR, ""), "eDP-1"); // empty -> primary
    assert_eq!(name(&XRANDR.replace("+*", "+"), ""), "eDP-1"); // no primary -> first
    assert_eq!(monitor_geometry(XRANDR, "HDMI-1").unwrap().unwrap().x, 1920);
    assert_eq!(monitor_geometry("", ""), Ok(None)); // xrandr missing: whole screen
    assert!(monitor_geometry(XRANDR, "DP-3").unwrap_err().contains("eDP-1, HDMI-1"));
}

#[test]
fn test_x11grab_captures_only_that_monitor() {
    let g = monitor_geometry(XRANDR, "HDMI-1").unwrap();
    let o = Opts { display: ":0.0".into(), geometry: g, ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("1.2.3.4"), Some(1), &o);
    let i = idx(&cmd, "-video_size");
    assert_eq!(&cmd[i..i + 4], ["-video_size", "2560x1440", "-i", ":0.0+1920,0"]);
    assert!(at(&cmd, "-vf").contains("scale=1920:1080:force_original_aspect_ratio=decrease"));
}

#[test]
fn test_capture_stays_on_the_x_screen() {
    let mon = |width, height, x| Monitor { name: "eDP-1".into(), width, height, x, y: 0, primary: true };
    // fractional scaling (#72): the monitor is listed one pixel larger than the screen
    let listed = parse_monitors("Monitors: 1\n 0: +*eDP-1 1229/309x692/174+0+0  eDP-1\n").remove(0);
    let g = clamp(listed.clone(), Some((1228, 691)));
    assert_eq!(g, mon(1228, 691, 0));
    let o = Opts { display: ":0.0".into(), geometry: Some(g), ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("1.2.3.4"), Some(1), &o);
    assert_eq!(at(&cmd, "-video_size"), "1228x691");
    // a second monitor that ends one pixel past the edge: only its width changes
    assert_eq!(clamp(mon(1281, 720, 1920), Some((3200, 1200))), mon(1280, 720, 1920));
    // the screen's size is unknown: as listed
    assert_eq!(clamp(listed.clone(), None), listed);
    // it fits, also beside a TV screen that SCREEN=extend added
    assert_eq!(clamp(mon(1920, 1080, 1920), Some((3840, 1080))), mon(1920, 1080, 1920));
    // not on the screen at all: nothing to cut to, ffmpeg says what is wrong
    assert_eq!(clamp(mon(1920, 1080, 1920), Some((1920, 1080))), mon(1920, 1080, 1920));
}

#[test]
fn probe() {
    assert_eq!(probe_args("libx264").join(" "), "-f lavfi -i testsrc2=s=640x360:d=0.2 -c:v libx264");
    assert_eq!(probe_args("h264_vaapi")[..2], ["-vaapi_device", VAAPI_DEVICE]);
}

#[test]
fn nvenc_hands_out_each_frame_at_once() {
    let o = Opts { encoder: "h264_nvenc".into(), ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("1.2.3.4"), Some(1), &o);
    assert_eq!(at(&cmd, "-delay"), "0");
    assert_eq!(at(&cmd, "-zerolatency"), "1");
    assert_eq!(at(&cmd, "-bf"), "0");
}

#[test]
fn ffmpeg_lost_message() {
    assert_eq!(
        ffmpeg_lost("signal: 9 (SIGKILL)"),
        "ffmpeg stopped (signal: 9 (SIGKILL)): nothing was being sent to the TV"
    );
}

#[test]
fn ffmpeg91_gets_no_input_queue_option() {
    // ffmpeg 9.1 exits on -thread_queue_size given to an input (GitHub issue #8)
    let o = Opts { monitor: Some("m.monitor".into()), input_queue: false, ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("1.2.3.4"), Some(1), &o);
    assert!(!cmd.iter().any(|a| a == "-thread_queue_size"), "{cmd:?}");
    assert_eq!(at(&cmd, "-fragment_size"), "1920");
    assert!(cmd.iter().any(|a| a == "pulse"));
}

#[test]
fn a_device_is_recorded_with_oss_on_freebsd_only() {
    let o = Opts { monitor: Some("/dev/dsp.loop".into()), input_queue: false, ..Opts::default() };
    let cmd = build_cmd(&neg(1280, 720, 30, "high"), Some("1.2.3.4"), Some(1), &o);
    let has = |a: &str| cmd.iter().any(|c| c == a);
    if cfg!(target_os = "freebsd") {
        assert!(has("oss") && !has("pulse") && !has("-fragment_size"), "{cmd:?}");
        assert_eq!((at(&cmd, "-sample_rate"), at(&cmd, "-channels")), ("48000", "2"));
        assert_eq!(at(&cmd, "-af"), "aresample=async=240:first_pts=0");
        assert_eq!(at(&cmd, "-isync"), "0");
    } else {
        assert!(has("pulse") && !has("oss") && !has("-isync"), "{cmd:?}");
        assert_eq!(at(&cmd, "-fragment_size"), "1920");
        assert_eq!(at(&cmd, "-af"), "aresample=async=1:first_pts=0");
    }
    assert!(has("/dev/dsp.loop") && has("1:a"));
}

#[test]
fn render_nodes_in_number_order() {
    let names = ["card1", "renderD129", "card0", "renderD128", "renderD130", "renderDx", "by-path", "renderD128"];
    assert_eq!(render_nodes(&names), ["/dev/dri/renderD128", "/dev/dri/renderD129", "/dev/dri/renderD130"]);
    assert!(render_nodes::<&str>(&[]).is_empty());
    assert_eq!(vaapi_devices("/dev/dri/renderD129"), ["/dev/dri/renderD129"]); // set: only that one, no listing
}

/// GitHub issue #20: NVIDIA on renderD128 (no VA-API encode), Intel on renderD129.
#[test]
fn vaapi_tries_every_render_node() {
    let devs = ["/dev/dri/renderD128".to_string(), "/dev/dri/renderD129".to_string()];
    let ok = Probe { ok: true, error: String::new() };
    let fail = |msg: &str| Probe { ok: false, error: msg.into() };
    let mut calls = Vec::new();
    let c = choose_encoder("auto", &devs, |enc, rc, dev| {
        calls.push((enc.to_string(), rc, dev.to_string()));
        match (enc, dev) {
            ("h264_vaapi", "/dev/dri/renderD129") => ok.clone(),
            _ => fail("Input/output error"),
        }
    })
    .unwrap();
    assert_eq!((c.name.as_str(), c.rc), ("h264_vaapi", RateControl::Cbr));
    assert_eq!(c.device.as_deref(), Some("/dev/dri/renderD129"));
    assert_eq!(c.describe(), "h264_vaapi CBR on /dev/dri/renderD129");
    assert!(c.note.is_none());
    assert_eq!(calls[0].0, "h264_nvenc");
    assert_eq!(calls[0].2, "", "only h264_vaapi gets a device");

    // CBR on the second GPU beats CQP on the first
    let c = choose_encoder("h264_vaapi", &devs, |_, rc, dev| {
        if dev.ends_with("128") && rc == RateControl::Cqp || dev.ends_with("129") && rc == RateControl::Cbr {
            ok.clone()
        } else {
            fail("no")
        }
    })
    .unwrap();
    assert_eq!((c.rc, c.device.as_deref()), (RateControl::Cbr, Some("/dev/dri/renderD129")));

    // CQP: the note quotes the CBR error of the node it runs on, not the NVIDIA one
    let c = choose_encoder("h264_vaapi", &devs, |_, rc, dev| match (rc, dev) {
        (RateControl::Cqp, "/dev/dri/renderD129") => ok.clone(),
        (_, "/dev/dri/renderD129") => fail("Driver does not support CBR RC mode"),
        _ => fail("Input/output error"),
    })
    .unwrap();
    assert_eq!((c.rc, c.device.as_deref()), (RateControl::Cqp, Some("/dev/dri/renderD129")));
    let note = c.note.unwrap();
    assert!(note.contains("does not support CBR") && !note.contains("Input/output"), "{note}");

    // none: each node's error, named
    let c = choose_encoder("auto", &devs, |enc, _, dev| {
        if enc == "libx264" {
            ok.clone()
        } else {
            fail(&format!("bad {}", dev.rsplit('/').next().unwrap()))
        }
    })
    .unwrap();
    assert_eq!((c.name.as_str(), c.device.as_deref()), ("libx264", None));
    let note = c.note.unwrap();
    assert!(note.contains("/dev/dri/renderD128: bad renderD128; /dev/dri/renderD129: bad renderD129"), "{note}");
}

#[test]
fn build_cmd_uses_the_probed_vaapi_device() {
    let o = Opts { encoder: "h264_vaapi".into(), vaapi_device: "/dev/dri/renderD129".into(), ..Opts::default() };
    let cmd = build_cmd(&neg(1920, 1080, 30, "high"), Some("192.168.49.2"), Some(22222), &o);
    assert_eq!(at(&cmd, "-vaapi_device"), "/dev/dri/renderD129");
}

#[test]
fn xauthority_follows_the_session() {
    let env = |pairs: &[(&str, &str)]| -> Env { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    // SDDM (XFCE, Plasma X11) keeps the cookie in /tmp, not ~/.Xauthority: x11grab must get that file
    assert_eq!(xauthority(&env(&[("XAUTHORITY", "/tmp/xauth_abc"), ("HOME", "/h")])), "/tmp/xauth_abc");
    assert_eq!(xauthority(&env(&[("XAUTHORITY", ""), ("HOME", "/h")])), "/h/.Xauthority");
    assert_eq!(xauthority(&env(&[("HOME", "/h")])), "/h/.Xauthority");
}

fn sh(script: String) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script]
}

/// Waits for `done`, 10 s at most: a stand-in that never gets there fails the test and does not hang it. The programs of
/// a `Capture` end with it, also then.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "waited 10 s for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `check` until it says something (or 30 s).
fn next_check(c: &mut Capture) -> Result<String, String> {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if let Some(why) = c.check()? {
            return Ok(why);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the capture neither ended nor failed");
}

#[test]
fn gst_ends_at_the_first_critical_and_leaves_no_core() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let gst = sh("echo $G_DEBUG $(ulimit -Hc)".into());
    let ff = sh(format!("cat > {}", out.display()));
    let mut p = start(&ff, ":0", &Env::new(), Some((&gst, -1))).unwrap();
    assert!(p.ffmpeg().wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "fatal-criticals 0\n");
}

/// Seen with a core_pattern that is a pipe, the default with systemd-coredump and apport.
#[test]
fn an_abort_of_gst_starts_no_core_dump() {
    use std::os::unix::process::ExitStatusExt;
    let gst = sh("kill -TRAP $$".into());
    let mut p = start(&sh("cat".into()), ":0", &Env::new(), Some((&gst, -1))).unwrap();
    let st = p.procs[0].wait().unwrap();
    assert_eq!(st.signal(), Some(libc::SIGTRAP));
    assert!(!st.core_dumped(), "{st}");
    p.ffmpeg().wait().unwrap();
}

/// GitHub issue #22: gst aborts when the shared window shrinks; only gst and ffmpeg start again.
#[test]
fn a_capture_that_ended_is_started_again() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let o = out.display();
    // the first gst aborts like a fatal critical once ffmpeg has its frame, the second one runs on
    let gst = sh(format!(
        "[ -s {o} ] && echo again && exec sleep 60; echo first; until [ -s {o} ]; do sleep 0.01; done; kill -TRAP $$"
    ));
    let ff = sh(format!("while read -r l; do echo $l >> {o}; done"));
    let mut c = Capture::start(ff, ":0", &Env::new(), Some((gst, -1)), None).unwrap();
    let why = next_check(&mut c).unwrap();
    assert!(why.starts_with("GStreamer stopped (signal: 5") && why.ends_with("change size?"), "{why}");
    let end = Instant::now() + Duration::from_secs(30);
    while !std::fs::read_to_string(&out).unwrap().contains("again\n") && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(c.check(), Ok(None), "the new capture runs");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "first\nagain\n");
}

/// Only the first stream of a TV session leaves out the first sound; one that is started again leaves out nothing.
#[test]
fn a_capture_that_is_started_again_keeps_all_of_the_sound() {
    let n = Negotiated { audio: "AAC".into(), ssrc: 305, ..neg(1280, 720, 30, "high") };
    let o = Opts { monitor: Some("m.monitor".into()), drops_sound: true, ..Opts::default() };
    let cmd = build_cmd(&n, Some("192.168.49.2"), Some(22222), &o);
    let first = cmd[cmd.len() - 1].clone();
    assert!(first.contains(":rtp_muxer_options=ssrc=305:bsfs/a="), "{first}");
    assert_eq!(
        resumed(cmd.clone()),
        build_cmd(&n, Some("192.168.49.2"), Some(22222), &Opts { drops_sound: false, ..o })
    );
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    // stands for ffmpeg: writes down its last arguments and ends, and with it the capture
    let mut ff = sh(format!("printf '%s\\n' \"$0 $*\" >> {}; exit 1", out.display()));
    ff.extend(cmd[cmd.len() - 2..].to_vec());
    let mut c = Capture::start(ff, ":0", &Env::new(), Some((sh("exec sleep 60".into()), -1)), None).unwrap();
    next_check(&mut c).unwrap();
    next_check(&mut c).unwrap();
    let runs = std::fs::read_to_string(&out).unwrap();
    let url = resumed(cmd).pop().unwrap();
    assert!(url.starts_with("rtp://"));
    assert_eq!(runs.lines().take(2).collect::<Vec<_>>(), [format!("tee {first}"), format!("rtp_mpegts {url}")]);
}

/// The process that is seen ended first need not be the one that ended the other.
#[test]
fn the_process_that_ended_the_capture_is_named() {
    let named = |gst: &str, ff: &str| {
        let mut p = start(&sh(ff.into()), ":0", &Env::new(), Some((&sh(gst.into()), -1))).unwrap();
        while p.procs.iter_mut().all(|c| matches!(c.try_wait(), Ok(None))) {
            std::thread::sleep(Duration::from_millis(1));
        }
        p.ended().unwrap()
    };
    // gst closes the pipe, ffmpeg is gone at once, gst a little later
    assert_eq!(named("exec >&-; sleep 0.1; exit 1", "cat"), "GStreamer stopped (exit status: 1)");
    let frames = "while :; do echo frame; done";
    assert_eq!(named(frames, "exit 234"), "ffmpeg stopped (exit status: 234)");
    // ffmpeg closes the pipe, gst is gone at once (SIGPIPE), ffmpeg a little later
    assert_eq!(named(frames, "exec <&-; sleep 0.1; exit 234"), "ffmpeg stopped (exit status: 234)");
}

#[test]
fn a_capture_that_dies_at_once_is_given_up() {
    let mut c = Capture::start(sh("cat".into()), ":0", &Env::new(), Some((sh("exit 1".into()), -1)), None).unwrap();
    for _ in 0..MAX_RESTARTS {
        assert_eq!(next_check(&mut c).unwrap(), "GStreamer stopped (exit status: 1)");
    }
    let e = next_check(&mut c).unwrap_err(); // start.rs: the stream is lost, session.rs joins the TV again
    assert_eq!(e, "the screen capture keeps ending (8 restarts in 60 s): GStreamer stopped (exit status: 1)");
}

#[test]
fn restarts_are_counted_per_window() {
    let (t0, mut r) = (Instant::now(), Restarts::default());
    assert!((0..MAX_RESTARTS).all(|i| r.allow(t0 + Duration::from_secs(i as u64))));
    assert!(!r.allow(t0 + Duration::from_secs(30)));
    assert!(r.allow(t0 + RESTART_WINDOW), "the first one has aged out");
    assert!(!r.allow(t0 + RESTART_WINDOW));
}

/// GitHub issue #22: not every change of size ends gst; it may run on and send nothing new.
#[test]
fn a_new_size_starts_a_running_capture_again() {
    use std::{cell::Cell, rc::Rc};
    let gst = sh("exec sleep 60".into());
    let mut c = Capture::start(sh("cat".into()), ":0", &Env::new(), Some((gst, -1)), None).unwrap();
    let size = Rc::new(Cell::new((1280, 720)));
    let s = size.clone();
    c.read_size = Box::new(move || Poll::Ready(Some(s.get())));
    let read = |c: &mut Capture| {
        c.size_read = Instant::now() - SIZE_EVERY;
        c.check()
    };
    // more often than MAX_RESTARTS: a change of size is not a capture that keeps ending
    for i in 0..=MAX_RESTARTS as u32 {
        let old = c.pipeline.procs[0].id();
        assert_eq!(read(&mut c), Ok(None), "the size it was started with");
        size.set((800 + i, 450));
        assert_eq!(read(&mut c), Ok(None), "not settled yet");
        assert_eq!(read(&mut c), Ok(Some(format!("the shared window is now {}x450", 800 + i))));
        assert_ne!(c.pipeline.procs[0].id(), old, "a new gst");
    }
}

/// The window has another size for a moment and then the old one again: gst can stand after that as well.
#[test]
fn a_size_that_goes_back_starts_a_running_capture_again_once() {
    let gst = sh("exec sleep 60".into());
    let mut c = Capture::start(sh("cat".into()), ":0", &Env::new(), Some((gst, -1)), None).unwrap();
    let mut sizes = [(1280, 720), (1000, 600), (1280, 720), (1280, 720), (1280, 720)].into_iter();
    c.read_size = Box::new(move || Poll::Ready(sizes.next()));
    let mut read = || {
        c.size_read = Instant::now() - SIZE_EVERY;
        c.check()
    };
    assert_eq!((read(), read()), (Ok(None), Ok(None)), "one reading of the other size");
    assert_eq!(read(), Ok(Some("the shared window is now 1280x720".into())));
    assert_eq!((read(), read()), (Ok(None), Ok(None)));
}

/// The new size that ended gst is not a reason for a second restart.
#[test]
fn a_capture_that_ended_for_a_new_size_is_started_again_once() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("mark");
    let m = mark.display();
    let gst = sh(format!("[ -e {m} ] && exec sleep 60; : > {m}; kill -TRAP $$"));
    let mut c = Capture::start(sh("cat".into()), ":0", &Env::new(), Some((gst, -1)), None).unwrap();
    c.read_size = Box::new(|| Poll::Ready(Some((640, 480))));
    c.size.current = Some((1280, 720));
    until("the first gst to end", || !matches!(c.pipeline.procs[0].try_wait(), Ok(None)));
    assert!(next_check(&mut c).unwrap().starts_with("GStreamer stopped"));
    for _ in 0..3 {
        c.size_read = Instant::now() - SIZE_EVERY;
        assert_eq!(c.check(), Ok(None));
    }
}

/// The size goes on changing after the capture ended: the new one starts when it has settled, and only once.
#[test]
fn a_capture_that_ended_during_a_resize_waits_for_the_size() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("mark");
    let m = mark.display();
    let gst = sh(format!("[ -e {m} ] && exec sleep 60; : > {m}; kill -TRAP $$"));
    let mut c = Capture::start(sh("cat".into()), ":0", &Env::new(), Some((gst, -1)), None).unwrap();
    let reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let n = reads.clone();
    c.read_size = Box::new(move || {
        n.set(n.get() + 1);
        Poll::Ready(Some([(1200, 700), (900, 600), (640, 480)][n.get().min(3) - 1]))
    });
    c.size.current = Some((1280, 720));
    until("the first gst to end", || !matches!(c.pipeline.procs[0].try_wait(), Ok(None)));
    assert!(next_check(&mut c).unwrap().starts_with("GStreamer stopped"));
    assert_eq!(reads.get(), 4, "two readings that agree");
    // the size can't be read: no wait
    c.read_size = Box::new(|| Poll::Ready(None));
    c.pipeline.terminate(Duration::ZERO);
    assert!(c.check().unwrap().is_some());
}

/// `check` runs in the session loop: it goes on while the size is still being read, and starts the capture after that.
#[test]
fn a_capture_that_ended_is_not_started_before_the_size_is_known() {
    use std::{cell::Cell, rc::Rc};
    let mut c =
        Capture::start(sh("cat".into()), ":0", &Env::new(), Some((sh("exec sleep 60".into()), -1)), None).unwrap();
    let answer = Rc::new(Cell::new(Poll::Pending));
    let a = answer.clone();
    c.read_size = Box::new(move || a.get());
    c.pipeline.terminate(Duration::from_secs(5));
    for _ in 0..3 {
        assert_eq!(c.check(), Ok(None));
    }
    answer.set(Poll::Ready(None));
    assert!(c.check().unwrap().unwrap().starts_with("GStreamer stopped"));
    assert_eq!(c.check(), Ok(None), "started once");
}

/// The stream keeps a size from the middle of the change while nothing reads it, and has the new one as soon as the new
/// gst does: that is not a reason for a second restart.
#[test]
fn a_size_that_changes_with_the_new_capture_is_no_second_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (mark, reader) = (dir.path().join("mark"), dir.path().join("reader"));
    let (m, r) = (mark.display(), reader.display());
    let gst = sh(format!("[ -e {m} ] && {{ : > {r}; exec sleep 60; }}; : > {m}; kill -TRAP $$"));
    let mut c = Capture::start(sh("cat".into()), ":0", &Env::new(), Some((gst, -1)), None).unwrap();
    let there = reader.clone();
    c.read_size = Box::new(move || Poll::Ready(Some(if there.exists() { (900, 600) } else { (701, 501) })));
    c.size.current = Some((500, 400));
    until("the first gst to end", || !matches!(c.pipeline.procs[0].try_wait(), Ok(None)));
    assert!(next_check(&mut c).unwrap().starts_with("GStreamer stopped"));
    until("the second gst to start", || reader.exists());
    for _ in 0..3 {
        c.size_read = Instant::now() - SIZE_EVERY;
        assert_eq!(c.check(), Ok(None), "a second restart");
    }
    assert_eq!(c.size.current, Some((900, 600)));
}

#[test]
fn size_watch_waits_for_a_settled_new_size() {
    let (small, big) = (Some((890, 970)), Some((1920, 1080)));
    let mut w = SizeWatch::default();
    assert_eq!(w.changed(None), None, "pw-dump did not answer");
    assert_eq!((w.changed(small), w.changed(small)), (None, None), "the first reading is the size");
    assert_eq!(w.changed(Some((1200, 1000))), None, "in the middle of an animation");
    assert_eq!(w.changed(big), None, "still moving");
    assert_eq!(w.changed(None), None);
    assert_eq!(w.changed(big), big, "twice the same");
    assert_eq!(w.changed(small), None);
    assert_eq!(w.changed(big), big, "went back before it settled");
    assert_eq!(w.changed(big), None, "said once");
    assert_eq!(w.changed(small), None);
    assert_eq!(w.changed(small), small);
}

#[test]
fn x11_capture_is_not_started_again() {
    let mut c = Capture::start(sh("exit 3".into()), ":0", &Env::new(), None, None).unwrap();
    assert_eq!(next_check(&mut c), Err(ffmpeg_lost("exit status: 3")));
}

/// What leaves on the wire: build_cmd's own encoder and muxer options, run on test sources against a local socket.
#[test]
fn rtp_datagrams_carry_seven_ts_packets_with_the_wifi_display_pids() {
    use std::net::UdpSocket;
    let have = std::process::Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output();
    if !have.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libx264")) {
        eprintln!("skipped: no ffmpeg with libx264");
        return;
    }
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
    let port = sock.local_addr().unwrap().port();
    let n = Negotiated::new(640, 480, 30, "baseline", "3.1", "AAC", port);
    let o = Opts { encoder: "libx264".into(), monitor: Some("m".into()), source: "raw".into(), ..Opts::default() };
    let cmd = build_cmd(&n, Some("127.0.0.1"), Some(0), &o);
    let from = cmd.iter().position(|a| a == "-map").unwrap();
    let mut args: Vec<String> =
        "-nostdin -loglevel error -re -f lavfi -i testsrc2=s=640x480:r=30 -re -f lavfi -i sine=r=48000 -t 2"
            .split(' ')
            .map(String::from)
            .collect();
    args.extend(cmd[from..].iter().map(|a| a.replace("localport=0&", "")));
    let mut child = std::process::Command::new("ffmpeg").args(&args).spawn().unwrap();
    let mut buf = [0; 2048];
    let (mut pids, mut tsid, mut pmt_pid) = (std::collections::BTreeSet::new(), 0, 0);
    for _ in 0..150 {
        let len = sock.recv(&mut buf).expect("RTP from ffmpeg");
        assert_eq!(len, 12 + 7 * 188);
        assert_eq!(buf[1] & 0x7f, 33); // MPEG-TS
        for t in buf[12..len].chunks(188) {
            assert_eq!(t[0], 0x47);
            let pid = (u16::from(t[1] & 0x1f) << 8) | u16::from(t[2]);
            pids.insert(pid);
            if pid == 0 && t[1] & 0x40 != 0 && t[3] & 0x30 == 0x10 {
                let pat = &t[5 + usize::from(t[4])..];
                tsid = u16::from_be_bytes([pat[3], pat[4]]);
                pmt_pid = u16::from_be_bytes([pat[10], pat[11]]) & 0x1fff;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!((tsid, pmt_pid), (0x4b47, 0x0100));
    assert!(pids.contains(&0x1011) && pids.contains(&0x1100), "{pids:?}");
}
