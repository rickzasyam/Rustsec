use anyhow::{anyhow, Result};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};
use rustsec_net::lan::{detect_local_lan_ipv4, discover_lan_hosts};
use rustsec_net::now_us_u32;
use rustsec_net::punch::{establish_p2p_path, establish_wss_relay_path, PathKind, WssRelayLink};
use rustsec_net::signaling_client::SignalingClient;
use rustsec_net::stun::{build_candidates, probe_nat};
use rustsec_net::transport::{ReceivedEvent, RustsecTransport};
use rustsec_protocol::audio::decode_stereo_adpcm;
use rustsec_protocol::crypto::PeerRole;
use rustsec_protocol::packet::{
    AckFeedback, InputGamepadEvent, InputKeyEvent, InputMouseEvent, StreamMode,
};
use rustsec_protocol::signaling::{
    CandidateKind, ClientToSignal, EndpointCandidate, HostRecord, SignalToClient,
};
use serde::Serialize;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

enum AndroidOutgoing {
    Mouse(InputMouseEvent),
    Key(InputKeyEvent),
    Gamepad(InputGamepadEvent),
    Stop,
}

struct SessionHandle {
    tx: mpsc::Sender<AndroidOutgoing>,
}

#[derive(Serialize)]
struct LanHostJson {
    peer_id: String,
    display_name: String,
    addr: String,
    gpu_name: String,
    supports_hevc_10bit: bool,
    supports_chroma_444: bool,
}

#[derive(Serialize)]
struct WanFetchResultJson {
    hosts: Vec<HostRecord>,
    error: Option<String>,
}

#[derive(Serialize)]
struct NetworkProbeJson {
    lan_ip: Option<String>,
    public_addr: Option<String>,
    nat_type: String,
    stun_rtt_ms: Option<f32>,
    verdict: String,
}

fn mode_from_int(v: jint) -> StreamMode {
    match v {
        0 => StreamMode::Work444,
        1 => StreamMode::GameLan,
        _ => StreamMode::GameWan,
    }
}

fn jstring_to_rust(env: &mut JNIEnv, s: JString) -> String {
    env.get_string(&s)
        .map(|js| js.into())
        .unwrap_or_default()
}

fn emit_log(vm: &JavaVM, cb: &GlobalRef, level: &str, msg: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let (Ok(jl), Ok(jm)) = (env.new_string(level), env.new_string(msg)) {
            let _ = env.call_method(
                cb.as_obj(),
                "onLog",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&jl), JValue::Object(&jm)],
            );
        }
    }
}

fn emit_connected(vm: &JavaVM, cb: &GlobalRef, path: &str, addr: &str, rtt_ms: f32) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let (Ok(jp), Ok(ja)) = (env.new_string(path), env.new_string(addr)) {
            let _ = env.call_method(
                cb.as_obj(),
                "onConnected",
                "(Ljava/lang/String;Ljava/lang/String;F)V",
                &[
                    JValue::Object(&jp),
                    JValue::Object(&ja),
                    JValue::Float(rtt_ms as jfloat),
                ],
            );
        }
    }
}

fn emit_video(
    vm: &JavaVM,
    cb: &GlobalRef,
    frame_id: u32,
    codec: u8,
    width: u16,
    height: u16,
    is_keyframe: bool,
    data: &[u8],
) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(arr) = env.byte_array_from_slice(data) {
            let _ = env.call_method(
                cb.as_obj(),
                "onVideoFrame",
                "(IIIIZ[B)V",
                &[
                    JValue::Int(frame_id as jint),
                    JValue::Int(codec as jint),
                    JValue::Int(width as jint),
                    JValue::Int(height as jint),
                    JValue::Bool(u8::from(is_keyframe)),
                    JValue::Object(&JObject::from(arr)),
                ],
            );
        }
    }
}

fn emit_audio_pcm(vm: &JavaVM, cb: &GlobalRef, pcm16: &[i16]) {
    if let Ok(mut env) = vm.attach_current_thread() {
        let mut bytes = Vec::with_capacity(pcm16.len() * 2);
        for &s in pcm16 {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        if let Ok(arr) = env.byte_array_from_slice(&bytes) {
            let _ = env.call_method(
                cb.as_obj(),
                "onAudioPcm",
                "([B)V",
                &[JValue::Object(&JObject::from(arr))],
            );
        }
    }
}

fn emit_rumble(vm: &JavaVM, cb: &GlobalRef, large: u8, small: u8) {
    if let Ok(mut env) = vm.attach_current_thread() {
        let _ = env.call_method(
            cb.as_obj(),
            "onGamepadRumble",
            "(II)V",
            &[JValue::Int(large as jint), JValue::Int(small as jint)],
        );
    }
}

fn emit_telemetry(
    vm: &JavaVM,
    cb: &GlobalRef,
    rtt_ms: f32,
    fps: f32,
    loss_pct: f32,
    fec_recoveries: u64,
    path: &str,
) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(jp) = env.new_string(path) {
            let _ = env.call_method(
                cb.as_obj(),
                "onTelemetry",
                "(FFFJLjava/lang/String;)V",
                &[
                    JValue::Float(rtt_ms),
                    JValue::Float(fps),
                    JValue::Float(loss_pct),
                    JValue::Long(fec_recoveries as jlong),
                    JValue::Object(&jp),
                ],
            );
        }
    }
}

fn emit_disconnected(vm: &JavaVM, cb: &GlobalRef, reason: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(jr) = env.new_string(reason) {
            let _ = env.call_method(
                cb.as_obj(),
                "onDisconnected",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jr)],
            );
        }
    }
}

async fn run_android_client_loop(
    vm: Arc<JavaVM>,
    cb: GlobalRef,
    mut transport: RustsecTransport,
    path_str: String,
    remote_label: String,
    initial_rtt_ms: f32,
    mut rx: mpsc::Receiver<AndroidOutgoing>,
) -> Result<()> {
    emit_log(
        &vm,
        &cb,
        "INFO",
        &format!(
            "Connected via {} ({}) — initial RTT {:.2} ms",
            path_str, remote_label, initial_rtt_ms
        ),
    );
    emit_connected(&vm, &cb, &path_str, &remote_label, initial_rtt_ms);

    let mut ack_interval = tokio::time::interval(Duration::from_millis(120));
    let mut ack_ticks = 0u32;
    let mut pending_echo_ts: Option<(u32, Instant)> = None;
    let mut frames_in_window = 0u32;
    let mut fps_window = Instant::now();
    let mut current_fps = 0.0f32;
    let mut last_rtt_ms = initial_rtt_ms;
    let mut logged_first_frame = false;

    loop {
        tokio::select! {
            Some(out) = rx.recv() => {
                match out {
                    AndroidOutgoing::Mouse(m) => { let _ = transport.send_input_mouse(&m).await; }
                    AndroidOutgoing::Key(k) => { let _ = transport.send_input_key(&k).await; }
                    AndroidOutgoing::Gamepad(g) => { let _ = transport.send_input_gamepad(&g).await; }
                    AndroidOutgoing::Stop => {
                        let _ = transport.send_disconnect().await;
                        break;
                    }
                }
            }
            _ = ack_interval.tick() => {
                ack_ticks += 1;
                let loss_pm = transport.estimated_loss_permille();
                // Once we've decoded our first frame, report >= 1 so an idle static desktop doesn't spam IDR keyframes
                let reported_fps_x10 = if logged_first_frame {
                    ((current_fps * 10.0) as u16).max(1)
                } else {
                    0
                };
                // Compensate for client ACK hold time & send 0 when idle so Host never sees fake RTT spikes!
                let echoed_ts = match pending_echo_ts.take() {
                    Some((ts, recv_at)) => ts.wrapping_add(recv_at.elapsed().as_micros() as u32),
                    None => 0,
                };
                let ack = AckFeedback {
                    highest_seq: 0,
                    echoed_send_ts_us: echoed_ts,
                    receiver_ts_us: now_us_u32(),
                    loss_permille: loss_pm,
                    jitter_us: 0,
                    decode_us: 0,
                    recv_fps_x10: reported_fps_x10,
                };
                let _ = transport.send_ack_feedback(&ack).await;
                let tel = transport.telemetry();
                if tel.congestion.rtt_ms > 0.05 {
                    last_rtt_ms = tel.congestion.rtt_ms;
                }
                emit_telemetry(
                    &vm,
                    &cb,
                    last_rtt_ms,
                    current_fps,
                    loss_pm as f32 / 10.0,
                    tel.fec_recoveries,
                    &path_str,
                );
                if ack_ticks % 16 == 0 {
                    transport.reset_loss_window();
                }
            }
            res = transport.recv_event() => {
                match res {
                    Ok(Some(ev)) => match ev {
                        ReceivedEvent::VideoFrame { frame, sender_ts_us, is_keyframe } => {
                            if !logged_first_frame {
                                logged_first_frame = true;
                                emit_log(
                                    &vm,
                                    &cb,
                                    "INFO",
                                    &format!(
                                        "First video frame received: id={} codec={:?} {}x{} ({} bytes, key={})",
                                        frame.frame_id, frame.codec, frame.width, frame.height, frame.data.len(), is_keyframe
                                    ),
                                );
                            }
                            pending_echo_ts = Some((sender_ts_us, Instant::now()));
                            frames_in_window += 1;
                            if fps_window.elapsed() >= Duration::from_millis(500) {
                                current_fps = frames_in_window as f32 / fps_window.elapsed().as_secs_f32();
                                frames_in_window = 0;
                                fps_window = Instant::now();
                            }
                            emit_video(
                                &vm,
                                &cb,
                                frame.frame_id,
                                frame.codec as u8,
                                frame.width,
                                frame.height,
                                is_keyframe,
                                &frame.data,
                            );
                        }
                        ReceivedEvent::AudioData(pkt) => {
                            if let Some(pcm) = decode_stereo_adpcm(&pkt) {
                                emit_audio_pcm(&vm, &cb, &pcm);
                            }
                        }
                        ReceivedEvent::GamepadRumble { large_motor, small_motor } => {
                            emit_rumble(&vm, &cb, large_motor, small_motor);
                        }
                        ReceivedEvent::Disconnect => break,
                        _ => {}
                    },
                    Ok(None) => {}
                    Err(e) => {
                        emit_log(&vm, &cb, "WARN", &format!("Stream link closed: {e}"));
                        break;
                    }
                }
            }
        }
    }

    emit_disconnected(&vm, &cb, "Session closed");
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeDeriveAccountSecret(
    mut env: JNIEnv,
    _class: JClass,
    username: JString,
    password: JString,
) -> jstring {
    let user = jstring_to_rust(&mut env, username);
    let pass = jstring_to_rust(&mut env, password);
    let secret = rustsec_protocol::crypto::derive_account_secret(&user, &pass);
    env.new_string(secret)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeProbeNetwork(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let json = tokio::runtime::Runtime::new()
        .ok()
        .and_then(|rt| {
            rt.block_on(async {
                let lan_ip = detect_local_lan_ipv4().map(|ip| ip.to_string());
                let sock = rustsec_net::bind_streaming_udp("0.0.0.0:0").ok()?;
                let stun = probe_nat(&sock).await;
                let verdict = match stun.nat_type {
                    rustsec_protocol::signaling::NatType::OpenInternet
                    | rustsec_protocol::signaling::NatType::EasyCone => {
                        "EXCELLENT: Direct P2P WAN UDP hole-punching supported!".into()
                    }
                    rustsec_protocol::signaling::NatType::HardSymmetric => {
                        "SYMMETRIC NAT (Office/4G): Can still punch directly to Home EasyCone PC!".into()
                    }
                    rustsec_protocol::signaling::NatType::Unknown => {
                        "STUN unreachable: Outbound UDP may be blocked by office firewall.".into()
                    }
                };
                let report = NetworkProbeJson {
                    lan_ip,
                    public_addr: stun.primary_public.map(|a| a.to_string()),
                    nat_type: format!("{:?}", stun.nat_type),
                    stun_rtt_ms: stun.rtt_ms,
                    verdict,
                };
                serde_json::to_string(&report).ok()
            })
        })
        .unwrap_or_else(|| r#"{"nat_type":"Error","verdict":"Probe failed"}"#.into());

    env.new_string(json)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeDiscoverLanHosts(
    env: JNIEnv,
    _class: JClass,
    timeout_ms: jint,
) -> jstring {
    let dur = Duration::from_millis(timeout_ms.clamp(300, 5000) as u64);
    let json = tokio::runtime::Runtime::new()
        .ok()
        .and_then(|rt| rt.block_on(discover_lan_hosts(dur)).ok())
        .map(|hosts| {
            let items: Vec<LanHostJson> = hosts
                .into_iter()
                .map(|h| LanHostJson {
                    peer_id: h.beacon.peer_id,
                    display_name: h.beacon.display_name,
                    addr: h.lan_addr.to_string(),
                    gpu_name: h.beacon.gpu_name,
                    supports_hevc_10bit: h.beacon.supports_hevc_10bit,
                    supports_chroma_444: h.beacon.supports_chroma_444,
                })
                .collect();
            serde_json::to_string(&items).unwrap_or_else(|_| "[]".into())
        })
        .unwrap_or_else(|| "[]".into());

    env.new_string(json)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeFetchWanHosts(
    mut env: JNIEnv,
    _class: JClass,
    signaling_url: JString,
    token: JString,
) -> jstring {
    let url = jstring_to_rust(&mut env, signaling_url);
    let secret = jstring_to_rust(&mut env, token);

    let result = tokio::runtime::Runtime::new()
        .map_err(|e| anyhow!(e))
        .and_then(|rt| {
            rt.block_on(async move {
                let mut sig = SignalingClient::connect(&url).await?;
                sig.send(&ClientToSignal::Authenticate {
                    account_token: secret,
                    peer_id: format!("android-{}", rand::random::<u32>()),
                    display_name: "Xiaomi-11T".into(),
                    is_host: false,
                })
                .await?;
                match sig.recv().await? {
                    SignalToClient::Authenticated { .. } => {}
                    SignalToClient::Error { message } => return Err(anyhow!(message)),
                    other => return Err(anyhow!("unexpected auth reply: {other:?}")),
                }
                sig.send(&ClientToSignal::ListHosts).await?;
                match sig.recv().await? {
                    SignalToClient::HostList { hosts } => Ok(hosts),
                    SignalToClient::Error { message } => Err(anyhow!(message)),
                    _ => Ok(Vec::new()),
                }
            })
        });

    let wrapper = match result {
        Ok(hosts) => WanFetchResultJson { hosts, error: None },
        Err(e) => WanFetchResultJson {
            hosts: Vec::new(),
            error: Some(e.to_string()),
        },
    };
    let json = serde_json::to_string(&wrapper).unwrap_or_else(|_| r#"{"hosts":[]}"#.into());

    env.new_string(json)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeStartSessionDirect(
    mut env: JNIEnv,
    _class: JClass,
    host_addr: JString,
    secret: JString,
    mode: jint,
    callback: JObject,
) -> jlong {
    let addr_str = jstring_to_rust(&mut env, host_addr);
    let secret_str = jstring_to_rust(&mut env, secret);
    let stream_mode = mode_from_int(mode);

    let Ok(vm) = env.get_java_vm() else { return 0 };
    let Ok(cb_ref) = env.new_global_ref(callback) else { return 0 };
    let vm = Arc::new(vm);

    let (tx, rx) = mpsc::channel::<AndroidOutgoing>(128);
    let handle = Box::new(SessionHandle { tx });

    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Runtime::new() else {
            emit_disconnected(&vm, &cb_ref, "Tokio init failed");
            return;
        };
        let res = rt.block_on(async {
            emit_log(&vm, &cb_ref, "INFO", &format!("Direct connect target={addr_str} mode={stream_mode:?}"));
            let target: SocketAddr = addr_str.parse()?;
            let sock = Arc::new(rustsec_net::bind_streaming_udp("0.0.0.0:0")?);
            let local_port = sock.local_addr()?.port();
            emit_log(&vm, &cb_ref, "INFO", &format!("Bound local UDP :{local_port} (4MB buf), sending PunchProbe..."));
            let cands = vec![EndpointCandidate {
                kind: match target.ip() {
                    std::net::IpAddr::V4(v4) if v4.is_private() || v4.is_loopback() => {
                        CandidateKind::LanV4
                    }
                    std::net::IpAddr::V6(_) => CandidateKind::WanV6,
                    _ => CandidateKind::StunV4,
                },
                addr: target,
                priority: 1000,
            }];
            let outcome = establish_p2p_path(
                &sock,
                1,
                &secret_str,
                PeerRole::Client,
                &cands,
                None,
                Duration::from_secs(5),
            )
            .await?;
            let transport = RustsecTransport::new(
                sock,
                outcome.remote_addr,
                outcome.path_kind,
                1,
                &secret_str,
                PeerRole::Client,
                stream_mode,
            );
            run_android_client_loop(
                Arc::clone(&vm),
                cb_ref.clone(),
                transport,
                outcome.path_kind.to_string(),
                outcome.remote_addr.to_string(),
                outcome.rtt_ms,
                rx,
            )
            .await
        });
        if let Err(e) = res {
            let msg = format!("Connect failed: {e}");
            emit_log(&vm, &cb_ref, "ERR", &msg);
            emit_disconnected(&vm, &cb_ref, &msg);
        }
    });

    Box::into_raw(handle) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeStartSessionWan(
    mut env: JNIEnv,
    _class: JClass,
    signaling_url: JString,
    host_id: JString,
    secret: JString,
    mode: jint,
    callback: JObject,
) -> jlong {
    let url = jstring_to_rust(&mut env, signaling_url);
    let target_host = jstring_to_rust(&mut env, host_id);
    let secret_str = jstring_to_rust(&mut env, secret);
    let stream_mode = mode_from_int(mode);

    let Ok(vm) = env.get_java_vm() else { return 0 };
    let Ok(cb_ref) = env.new_global_ref(callback) else { return 0 };
    let vm = Arc::new(vm);

    let (tx, rx) = mpsc::channel::<AndroidOutgoing>(128);
    let handle = Box::new(SessionHandle { tx });

    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Runtime::new() else {
            emit_disconnected(&vm, &cb_ref, "Tokio init failed");
            return;
        };
        let res = rt.block_on(async {
            emit_log(&vm, &cb_ref, "INFO", &format!("Starting Zero-VPN WAN session to '{target_host}' via {url}"));
            // Connect & Authenticate Signaling FIRST so STUN -> PunchProbe gap is <40ms (minimal Symmetric NAT port drift!)
            let mut sig = SignalingClient::connect(&url).await?;
            sig.send(&ClientToSignal::Authenticate {
                account_token: secret_str.clone(),
                peer_id: format!("android-{}", rand::random::<u32>()),
                display_name: "Xiaomi-11T".into(),
                is_host: false,
            })
            .await?;
            let _ = sig.recv().await?;

            let sock = Arc::new(rustsec_net::bind_streaming_udp("0.0.0.0:0")?);
            let local_port = sock.local_addr()?.port();
            let lan_ip = detect_local_lan_ipv4();
            let stun = probe_nat(&sock).await;
            emit_log(
                &vm,
                &cb_ref,
                "INFO",
                &format!(
                    "Phone STUN: public={:?} NAT={:?} lan={:?} local=:{local_port}",
                    stun.primary_public, stun.nat_type, lan_ip
                ),
            );
            let my_cands = build_candidates(lan_ip, local_port, &stun);

            sig.send(&ClientToSignal::RequestSession {
                target_host_id: target_host,
                client_nat: stun.nat_type,
                client_candidates: my_cands,
            })
            .await?;

            let (session_id, host_cands, relay_addr) = match sig.recv().await? {
                SignalToClient::SessionReady {
                    session_id,
                    host_candidates,
                    relay_addr,
                    ..
                } => (session_id, host_candidates, relay_addr),
                SignalToClient::Error { message } => return Err(anyhow!(message)),
                other => return Err(anyhow!("unexpected signaling reply: {other:?}")),
            };

            let cand_summary: Vec<String> = host_cands
                .iter()
                .map(|c| format!("{:?}:{}", c.kind, c.addr))
                .collect();
            emit_log(
                &vm,
                &cb_ref,
                "INFO",
                &format!(
                    "Session #{session_id} ready — punching {} host candidate(s): [{}] relay={:?}",
                    host_cands.len(),
                    cand_summary.join(", "),
                    relay_addr
                ),
            );

            let (transport, path_str, remote_label, initial_rtt) = match establish_p2p_path(
                &sock,
                session_id,
                &secret_str,
                PeerRole::Client,
                &host_cands,
                relay_addr,
                Duration::from_millis(3500),
            )
            .await
            {
                Ok(outcome) => (
                    RustsecTransport::new(
                        sock,
                        outcome.remote_addr,
                        outcome.path_kind,
                        session_id,
                        &secret_str,
                        PeerRole::Client,
                        stream_mode,
                    ),
                    outcome.path_kind.to_string(),
                    outcome.remote_addr.to_string(),
                    outcome.rtt_ms,
                ),
                Err(e) if relay_addr.is_none() => {
                    emit_log(
                        &vm,
                        &cb_ref,
                        "WARN",
                        &format!("Direct UDP blocked ({e}) — switching to Encrypted WSS Relay..."),
                    );
                    let (wtx, wrx) = sig.into_binary_relay_channels();
                    let mut link = WssRelayLink { tx: wtx, rx: wrx };
                    let rtt = establish_wss_relay_path(
                        &mut link,
                        session_id,
                        &secret_str,
                        PeerRole::Client,
                        Duration::from_secs(6),
                    )
                    .await?;
                    (
                        RustsecTransport::new_wss_relay(
                            link,
                            session_id,
                            &secret_str,
                            PeerRole::Client,
                            stream_mode,
                        ),
                        PathKind::WssRelay.to_string(),
                        format!("WSS Relay #{session_id}"),
                        rtt,
                    )
                }
                Err(e) => return Err(e),
            };

            run_android_client_loop(
                Arc::clone(&vm),
                cb_ref.clone(),
                transport,
                path_str,
                remote_label,
                initial_rtt,
                rx,
            )
            .await
        });
        if let Err(e) = res {
            let msg = format!("WAN P2P failed: {e}");
            emit_log(&vm, &cb_ref, "ERR", &msg);
            emit_disconnected(&vm, &cb_ref, &msg);
        }
    });

    Box::into_raw(handle) as jlong
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSendMouse(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    absolute: jboolean,
    x: jint,
    y: jint,
    buttons: jint,
    wheel_delta: jint,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const SessionHandle) };
    let _ = h.tx.try_send(AndroidOutgoing::Mouse(InputMouseEvent {
        absolute: absolute != 0,
        x,
        y,
        buttons: buttons as u8,
        wheel_delta: wheel_delta as i16,
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSendKey(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    vk_code: jint,
    pressed: jboolean,
    extended: jboolean,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const SessionHandle) };
    let _ = h.tx.try_send(AndroidOutgoing::Key(InputKeyEvent {
        vk_code: vk_code as u16,
        scan_code: 0,
        pressed: pressed != 0,
        extended: extended != 0,
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeSendGamepad(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    buttons: jint,
    lt: jint,
    rt: jint,
    lx: jint,
    ly: jint,
    rx: jint,
    ry: jint,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const SessionHandle) };
    let _ = h.tx.try_send(AndroidOutgoing::Gamepad(InputGamepadEvent {
        controller_index: 0,
        buttons: buttons as u16,
        left_trigger: lt.clamp(0, 255) as u8,
        right_trigger: rt.clamp(0, 255) as u8,
        thumb_lx: lx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        thumb_ly: ly.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        thumb_rx: rx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        thumb_ry: ry.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_rustsec_client_RustsecNative_nativeStopSession(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let boxed = unsafe { Box::from_raw(handle as *mut SessionHandle) };
    let _ = boxed.tx.try_send(AndroidOutgoing::Stop);
}
