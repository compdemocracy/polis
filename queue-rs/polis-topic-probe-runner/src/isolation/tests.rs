use super::*;
use serde_json::json;

const CONTAINER: &str = include_str!("../../tests/fixtures/inspection/container.json");
const IMAGE: &str = include_str!("../../tests/fixtures/inspection/image.json");
const PROGRAM: &str = "/opt/compare/polis-topic-compare";

fn id() -> String {
    "c0ffee".repeat(11)[..64].to_owned()
}

fn image_id() -> String {
    format!("sha256:{}", "ab".repeat(32))
}

fn plan() -> Plan {
    Plan {
        runtime: PathBuf::from("/usr/bin/docker"),
        image: "generated-local/compare:test".to_owned(),
        program: PROGRAM.to_owned(),
        dir: PathBuf::from("/work/scratch/request"),
        name: "probe-test-1".to_owned(),
        limits: Limits::default(),
    }
}

fn fill(text: &str, plan: &Plan) -> Value {
    let text = text
        .replace("@ID@", &id())
        .replace("@HOSTNAME@", &id()[..12])
        .replace("@NAME@", &plan.name)
        .replace("@SOURCE@", plan.dir.to_str().unwrap_or(""))
        .replace("@PROGRAM@", &plan.program)
        .replace("@IMAGE_ID@", &image_id())
        .replace("@IMAGE@", &plan.image);
    match crate::strict::parse(text.as_bytes()) {
        Ok(v) => v,
        Err(e) => panic!("{e:?}"),
    }
}

/// What a runtime that honours every setting reports for `plan()` (the
/// generated fixture, from real inspections).
fn honoured() -> Value {
    fill(CONTAINER, &plan())
}

fn image() -> Value {
    fill(IMAGE, &plan())
}

fn refused(edit: impl Fn(&mut Value)) -> Option<String> {
    let mut v = honoured();
    edit(&mut v);
    unhonoured(&plan(), &v, &image()).map(Cow::into_owned)
}

fn remove(v: &mut Value, path: &[&str]) {
    let Some((last, parents)) = path.split_last() else {
        panic!("empty path")
    };
    let mut at = v;
    for key in parents {
        at = &mut at[*key];
    }
    match at.as_object_mut() {
        Some(o) => assert!(o.remove(*last).is_some(), "{path:?} not in the fixture"),
        None => panic!("{path:?}"),
    }
}

#[test]
fn the_create_command_is_a_fixed_vector() {
    let mut with_scratch = plan();
    with_scratch.limits.scratch_bytes = 1 << 20;
    let args = with_scratch.create_args();
    assert_eq!(
        args,
        [
            "create",
            "--pull=never",
            "--name=probe-test-1",
            "--network=none",
            "--read-only",
            "--user=65534:65534",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--ipc=none",
            "--cgroupns=private",
            "--cpus=1.000",
            "--memory=1610612736",
            "--memory-swap=1610612736",
            "--pids-limit=16",
            "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=1048576",
            "--mount=type=bind,source=/work/scratch/request,target=/request,readonly",
            "--workdir=/request",
            "--log-driver=none",
            "--entrypoint=/opt/compare/polis-topic-compare",
            "generated-local/compare:test",
            "/request",
        ]
    );
    // Without scratch, the same less the tmpfs.
    let none = plan().create_args();
    assert_eq!(none.len(), args.len() - 1);
    assert!(!none.iter().any(|a| a.starts_with("--tmpfs")));
    // Every word but the verb, the image and the program's argument is one
    // of the runner's own options, and no word holds a space, a control
    // byte or a quote.
    for word in &none[1..none.len() - 2] {
        assert!(word.starts_with("--"), "{word}");
    }
    for word in &none {
        assert!(
            !word
                .bytes()
                .any(|b| b.is_ascii_control() || b == b' ' || b == b'"'),
            "{word}"
        );
    }
}

#[test]
fn a_value_that_could_carry_an_option_or_a_separator_is_refused_before_anything_is_made() {
    assert_eq!(plan().check(), Ok(()));
    let with = |edit: fn(&mut Plan)| {
        let mut p = plan();
        edit(&mut p);
        p.check()
    };
    for (edit, name) in [
        (
            (|p: &mut Plan| p.image = "--privileged".to_owned()) as fn(&mut Plan),
            "image",
        ),
        (|p| p.image = "-x".to_owned(), "image"),
        (|p| p.image = String::new(), "image"),
        (|p| p.image = "a b".to_owned(), "image"),
        (|p| p.image = "a,b".to_owned(), "image"),
        (|p| p.image = "a\0b".to_owned(), "image"),
        (|p| p.image = "a\nb".to_owned(), "image"),
        (|p| p.image = "a".repeat(256), "image"),
        (|p| p.program = "relative/compare".to_owned(), "entrypoint"),
        (|p| p.program = "/".to_owned(), "entrypoint"),
        (|p| p.program = "/opt/../bin/sh".to_owned(), "entrypoint"),
        (|p| p.program = "/opt//compare".to_owned(), "entrypoint"),
        (|p| p.program = "/opt/compare,x".to_owned(), "entrypoint"),
        (|p| p.program = "/opt/compare x".to_owned(), "entrypoint"),
        (|p| p.program = "/opt/compare\0".to_owned(), "entrypoint"),
        (|p| p.dir = PathBuf::from("/work/a,readonly=false"), "mount"),
        (|p| p.dir = PathBuf::from("/work/a\"b"), "mount"),
        (|p| p.dir = PathBuf::from("/work/a=b"), "mount"),
        (|p| p.dir = PathBuf::from("/work/a:b"), "mount"),
        (|p| p.dir = PathBuf::from("/work/a\nb"), "mount"),
        (|p| p.dir = PathBuf::from("work/relative"), "mount"),
        (|p| p.name = "-name".to_owned(), "name"),
        (|p| p.name = "noseparator".to_owned(), "name"),
        (|p| p.name = "a-b,c".to_owned(), "name"),
        (|p| p.limits.cpus_milli = 9, "cpus"),
        (|p| p.limits.cpus_milli = 1_024_001, "cpus"),
        (|p| p.limits.memory_bytes = (6 << 20) - 1, "memory"),
        (|p| p.limits.memory_bytes = 1 << 63, "memory"),
        (|p| p.limits.pids = 0, "pids-limit"),
        (|p| p.limits.pids = 1 << 63, "pids-limit"),
        (|p| p.limits.scratch_bytes = u64::MAX, "tmpfs"),
        (|p| p.limits.time_limit_ms = 99, "time-limit"),
        (|p| p.limits.stderr_bytes = u64::MAX, "stderr-bytes"),
    ] {
        assert_eq!(with(edit), Err(name), "{name}");
    }
}

#[test]
fn a_limit_is_digits_only_in_range_and_never_wraps() {
    assert_eq!(whole("16", 1, 100), Some(16));
    for text in [
        "", "+16", "-1", " 16", "16 ", "0x10", "1e3", "16.0", "101", "0",
    ] {
        assert_eq!(whole(text, 1, 100), None, "{text:?}");
    }
    assert_eq!(whole("18446744073709551616", 0, u64::MAX), None);
    assert_eq!(whole("018446744073709551615", 0, u64::MAX), None);
    assert_eq!(cpus_milli("1"), Some(1000));
    assert_eq!(cpus_milli("0.5"), Some(500));
    assert_eq!(cpus_milli("2.125"), Some(2125));
    assert_eq!(cpus_milli("0.01"), Some(10));
    assert_eq!(cpus_milli("1024"), Some(1_024_000));
    for text in [
        // Wrapped to 0.250 in a release build before the sum was checked.
        "18446744073709551.866",
        "18446744073709551.615",
        "18446744073709552",
        "10000000000",
        "1024.001",
        "0.009",
        "0",
        "1.",
        ".5",
        "1.0000",
        "+1",
        "1e3",
        "1,5",
        "",
    ] {
        assert_eq!(cpus_milli(text), None, "{text:?}");
    }
}

#[test]
fn a_container_with_every_setting_is_honoured() {
    assert_eq!(unhonoured(&plan(), &honoured(), &image()), None);
    // With scratch, the tmpfs asked for.
    let mut p = plan();
    p.limits.scratch_bytes = 1 << 20;
    let mut v = fill(CONTAINER, &p);
    v["HostConfig"]["Tmpfs"] = json!({"/tmp": "rw,noexec,nosuid,nodev,size=1048576"});
    assert_eq!(unhonoured(&p, &v, &image()), None);
    // And the CPU in thousandths, in the runtime's own integer unit.
    let mut p = plan();
    p.limits.cpus_milli = 250;
    let mut v = fill(CONTAINER, &p);
    v["HostConfig"]["NanoCpus"] = json!(250_000_000);
    assert_eq!(unhonoured(&p, &v, &image()), None);
}

/// A setting's name and an edit of the inspection that undoes it.
type Undone = (&'static str, fn(&mut Value));

#[test]
fn each_setting_the_runtime_did_not_make_is_named() {
    let cases: [Undone; 30] = [
        ("network", |v| {
            v["HostConfig"]["NetworkMode"] = json!("bridge")
        }),
        ("read-only", |v| {
            v["HostConfig"]["ReadonlyRootfs"] = json!(false)
        }),
        ("user", |v| v["Config"]["User"] = json!("")),
        ("user", |v| v["Config"]["User"] = json!("0:0")),
        ("cap-drop", |v| {
            v["HostConfig"]["CapAdd"] = json!(["NET_RAW"])
        }),
        ("cap-drop", |v| v["HostConfig"]["CapDrop"] = json!(["all"])),
        ("cap-drop", |v| {
            v["HostConfig"]["CapDrop"] = json!(["ALL", "ALL"])
        }),
        ("privileged", |v| {
            v["HostConfig"]["Privileged"] = json!(true)
        }),
        ("no-new-privileges", |v| {
            v["HostConfig"]["SecurityOpt"] = json!(null)
        }),
        ("ipc", |v| v["HostConfig"]["IpcMode"] = json!("private")),
        ("pid-namespace", |v| {
            v["HostConfig"]["PidMode"] = json!("host")
        }),
        ("pid-namespace", |v| {
            v["HostConfig"]["PidMode"] = json!("private")
        }),
        ("userns", |v| v["HostConfig"]["UsernsMode"] = json!("host")),
        ("cpus", |v| v["HostConfig"]["NanoCpus"] = json!(0)),
        ("cpus", |v| v["HostConfig"]["CpuQuota"] = json!(50_000)),
        ("memory", |v| v["HostConfig"]["Memory"] = json!(0)),
        ("memory-swap", |v| v["HostConfig"]["MemorySwap"] = json!(-1)),
        ("pids-limit", |v| v["HostConfig"]["PidsLimit"] = json!(null)),
        ("tmpfs", |v| {
            v["HostConfig"]["Tmpfs"] = json!({"/tmp": "rw"})
        }),
        ("mount", |v| v["Mounts"][0]["RW"] = json!(true)),
        ("mount", |v| {
            v["Mounts"][0]["Propagation"] = json!("rshared")
        }),
        ("mount", |v| {
            v["HostConfig"]["Mounts"][0]["ReadOnly"] = json!(false)
        }),
        ("mount", |v| {
            v["Mounts"] = json!([
                v["Mounts"][0].clone(),
                {"Type": "volume", "Source": "", "Destination": "/data", "RW": true}
            ])
        }),
        ("log-driver", |v| {
            v["HostConfig"]["LogConfig"]["Type"] = json!("json-file")
        }),
        ("environment", |v| {
            v["Config"]["Env"] = json!(["LANG=C.UTF-8", "LEAKED=x"])
        }),
        ("image", |v| {
            v["Image"] = json!(format!("sha256:{}", "cd".repeat(32)))
        }),
        ("image", |v| {
            v["Config"]["Image"] = json!("generated-local/other:test")
        }),
        ("runtime", |v| v["HostConfig"]["Runtime"] = json!("runsc")),
        ("apparmor", |v| v["AppArmorProfile"] = json!("unconfined")),
        ("masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"] = json!([])
        }),
    ];
    for (name, edit) in cases {
        assert_eq!(refused(edit).as_deref(), Some(name), "{name}");
    }
}

#[test]
fn the_security_options_are_the_one_asked_for_exactly() {
    for options in [
        json!(["no-new-privileges", "no-new-privileges=false"]),
        json!(["no-new-privileges=false", "no-new-privileges"]),
        json!(["no-new-privileges", "no-new-privileges"]),
        json!(["no-new-privileges", "seccomp=unconfined"]),
        json!(["no-new-privileges:true"]),
        json!(["no-new-privileges=true"]),
        json!([]),
        json!("no-new-privileges"),
    ] {
        let o = options.clone();
        let mut v = honoured();
        v["HostConfig"]["SecurityOpt"] = o;
        assert_eq!(
            unhonoured(&plan(), &v, &image()).as_deref(),
            Some("no-new-privileges"),
            "{options}"
        );
    }
}

#[test]
fn the_command_and_the_entrypoint_are_exactly_the_ones_asked_for() {
    let cases: [fn(&mut Value); 8] = [
        |v| v["Config"]["Cmd"] = json!(["/request", null]),
        |v| v["Config"]["Cmd"] = json!(["/request", "--extra"]),
        |v| v["Config"]["Cmd"] = json!([]),
        |v| v["Config"]["Entrypoint"] = json!([PROGRAM, null]),
        |v| v["Config"]["Entrypoint"] = json!(["/bin/sh", "-c", PROGRAM]),
        |v| v["Args"] = json!(["/request", null]),
        |v| v["Path"] = json!("/bin/sh"),
        |v| v["Config"]["WorkingDir"] = json!("/"),
    ];
    for edit in cases {
        assert_eq!(refused(edit).as_deref(), Some("entrypoint"));
    }
}

#[test]
fn a_setting_whose_evidence_is_missing_is_named_and_never_assumed() {
    let cases: [(&str, &[&str]); 26] = [
        ("network", &["HostConfig", "NetworkMode"]),
        ("read-only", &["HostConfig", "ReadonlyRootfs"]),
        ("user", &["Config", "User"]),
        ("cap-drop", &["HostConfig", "CapAdd"]),
        ("cap-drop", &["HostConfig", "CapDrop"]),
        ("privileged", &["HostConfig", "Privileged"]),
        ("no-new-privileges", &["HostConfig", "SecurityOpt"]),
        ("ipc", &["HostConfig", "IpcMode"]),
        ("cgroupns", &["HostConfig", "CgroupnsMode"]),
        ("pid-namespace", &["HostConfig", "PidMode"]),
        ("cpus", &["HostConfig", "NanoCpus"]),
        ("memory", &["HostConfig", "Memory"]),
        ("memory-swap", &["HostConfig", "MemorySwap"]),
        ("pids-limit", &["HostConfig", "PidsLimit"]),
        ("mount", &["HostConfig", "Binds"]),
        ("mount", &["HostConfig", "VolumesFrom"]),
        ("mount", &["HostConfig", "Mounts"]),
        ("mount", &["Mounts"]),
        ("devices", &["HostConfig", "Devices"]),
        ("log-driver", &["HostConfig", "LogConfig"]),
        ("stdin", &["Config", "OpenStdin"]),
        ("environment", &["Config", "Env"]),
        ("entrypoint", &["Config", "Cmd"]),
        ("entrypoint", &["Path"]),
        ("ports", &["HostConfig", "PublishAllPorts"]),
        ("masked-paths", &["HostConfig", "MaskedPaths"]),
    ];
    for (name, path) in cases {
        let mut v = honoured();
        remove(&mut v, path);
        assert_eq!(
            unhonoured(&plan(), &v, &image()).as_deref(),
            Some(name),
            "{path:?}"
        );
    }
    // Tmpfs may be absent when no scratch was asked for, and only then.
    let mut with_scratch = plan();
    with_scratch.limits.scratch_bytes = 1 << 20;
    assert_eq!(
        unhonoured(&with_scratch, &fill(CONTAINER, &with_scratch), &image()).as_deref(),
        Some("tmpfs")
    );
    // The two device lists may be absent: absent and empty both mean none.
    let mut v = honoured();
    remove(&mut v, &["HostConfig", "DeviceRequests"]);
    remove(&mut v, &["HostConfig", "DeviceCgroupRules"]);
    assert_eq!(unhonoured(&plan(), &v, &image()), None);
    let mut v = honoured();
    v["HostConfig"]["DeviceRequests"] = json!([]);
    v["HostConfig"]["DeviceCgroupRules"] = json!([]);
    assert_eq!(unhonoured(&plan(), &v, &image()), None);
}

#[test]
fn a_device_request_or_a_device_rule_is_named() {
    let cases: [fn(&mut Value); 4] = [
        |v| {
            v["HostConfig"]["DeviceRequests"] =
                json!([{"Driver": "nvidia", "Count": 1, "Capabilities": [["gpu"]]}])
        },
        |v| v["HostConfig"]["DeviceRequests"] = json!({}),
        |v| v["HostConfig"]["DeviceCgroupRules"] = json!(["c 1:3 r"]),
        |v| v["HostConfig"]["Devices"] = json!([{"PathOnHost": "/dev/null"}]),
    ];
    for edit in cases {
        assert_eq!(refused(edit).as_deref(), Some("devices"));
    }
}

#[test]
fn a_limit_is_held_only_as_the_same_integer() {
    for (key, name, seen) in [
        ("NanoCpus", "cpus", json!(1.0e9)),
        ("NanoCpus", "cpus", json!("1000000000")),
        ("NanoCpus", "cpus", json!(250_000_000)),
        ("Memory", "memory", json!(1_610_612_736.0)),
        ("Memory", "memory", json!(1_610_612_737i64)),
        ("MemorySwap", "memory-swap", json!(1_610_612_737i64)),
        ("PidsLimit", "pids-limit", json!(16.0)),
        ("PidsLimit", "pids-limit", json!(-1)),
        ("PidsLimit", "pids-limit", json!(17)),
    ] {
        let mut v = honoured();
        v["HostConfig"][key] = seen.clone();
        assert_eq!(
            unhonoured(&plan(), &v, &image()).as_deref(),
            Some(name),
            "{key} {seen}"
        );
    }
    // A plan outside the ranges is never compared at all.
    let mut too_big = plan();
    too_big.limits.pids = 1 << 63;
    assert_eq!(
        unhonoured(&too_big, &honoured(), &image()).as_deref(),
        Some("arguments")
    );
}

#[test]
fn the_environment_must_be_the_image_s_own_exactly() {
    let cases: [fn(&mut Value); 6] = [
        |v| v["Config"]["Env"][0] = json!("PATH=/unexpected:/usr/bin:/bin"),
        |v| v["Config"]["Env"][1] = json!("LANG=unexpected"),
        |v| {
            v["Config"]["Env"] = json!([
                "PATH=/usr/local/bin:/usr/bin:/bin",
                "LANG=C.UTF-8",
                "LANG=C.UTF-8"
            ])
        },
        |v| v["Config"]["Env"] = json!(["LANG=C.UTF-8"]),
        |v| v["Config"]["Env"] = json!(["LANG=C.UTF-8", "PATH=/usr/local/bin:/usr/bin:/bin"]),
        |v| v["Config"]["Env"][1] = json!(7),
    ];
    for edit in cases {
        assert_eq!(refused(edit).as_deref(), Some("environment"));
    }
    // An image with an empty environment leaves the container none.
    let mut none = image();
    none["Config"]["Env"] = json!([]);
    let mut v = honoured();
    v["Config"]["Env"] = json!([]);
    assert_eq!(unhonoured(&plan(), &v, &none), None);
    assert_eq!(
        unhonoured(&plan(), &honoured(), &none).as_deref(),
        Some("environment")
    );
    // An image that reports no environment, or no id, is no evidence.
    let mut unreported = image();
    unreported["Config"]["Env"] = json!(null);
    assert_eq!(
        unhonoured(&plan(), &honoured(), &unreported).as_deref(),
        Some("environment")
    );
    let mut unnamed = image();
    remove(&mut unnamed, &["Id"]);
    assert_eq!(
        unhonoured(&plan(), &honoured(), &unnamed).as_deref(),
        Some("image")
    );
}

#[test]
fn what_the_container_takes_from_its_image_is_the_image_s_own() {
    // An image that declares a volume: the container's must say the same
    // (and its mounts, which hold only the request directory, refuse the
    // volume itself).
    let mut with_volume = image();
    with_volume["Config"]["Volumes"] = json!({"/data": {}});
    assert_eq!(
        unhonoured(&plan(), &honoured(), &with_volume).as_deref(),
        Some("mount")
    );
    let mut v = honoured();
    v["Config"]["Volumes"] = json!({"/data": {}});
    assert_eq!(unhonoured(&plan(), &v, &with_volume), None);
    assert_eq!(unhonoured(&plan(), &v, &image()).as_deref(), Some("mount"));
    // Labels: none on the image (null) and {} on the container are the same.
    let mut v = honoured();
    v["Config"]["Labels"] = json!({"generated": "x"});
    assert_eq!(unhonoured(&plan(), &v, &image()).as_deref(), Some("labels"));
    let mut v = honoured();
    v["Config"]["StopSignal"] = json!("SIGKILL");
    assert_eq!(
        unhonoured(&plan(), &v, &image()).as_deref(),
        Some("stop-signal")
    );
}

#[test]
fn a_field_the_runner_does_not_know_is_refused_by_name() {
    let cases: [Undone; 9] = [
        ("unknown:Generated", |v| v["Generated"] = json!(1)),
        ("unknown:HostConfig.Annotations", |v| {
            v["HostConfig"]["Annotations"] = json!({"x": "y"})
        }),
        ("unknown:HostConfig.KernelMemory", |v| {
            v["HostConfig"]["KernelMemory"] = json!(0)
        }),
        ("unknown:Config.ArgsEscaped", |v| {
            v["Config"]["ArgsEscaped"] = json!(true)
        }),
        ("unknown:Mounts.BindOptions", |v| {
            v["Mounts"][0]["BindOptions"] = json!({"Propagation": "rshared"})
        }),
        ("unknown:HostConfig.LogConfig.Extra", |v| {
            v["HostConfig"]["LogConfig"]["Extra"] = json!(null)
        }),
        ("unknown:HostConfig.RestartPolicy.Extra", |v| {
            v["HostConfig"]["RestartPolicy"]["Extra"] = json!(0)
        }),
        ("unknown:NetworkSettings.Networks.bridge", |v| {
            v["NetworkSettings"]["Networks"]["bridge"] = json!({})
        }),
        ("unknown:HostConfig.Tmpfs./data", |v| {
            v["HostConfig"]["Tmpfs"] = json!({"/data": "rw"})
        }),
    ];
    for (name, edit) in cases {
        let got = refused(edit);
        // Tmpfs asked for none: a tmpfs of any kind is `tmpfs`; with one
        // asked for, another key is named.
        if name.contains("Tmpfs") {
            assert_eq!(got.as_deref(), Some("tmpfs"));
            let mut p = plan();
            p.limits.scratch_bytes = 1 << 20;
            let mut v = fill(CONTAINER, &p);
            v["HostConfig"]["Tmpfs"] =
                json!({"/tmp": "rw,noexec,nosuid,nodev,size=1048576", "/data": "rw"});
            assert_eq!(unhonoured(&p, &v, &image()).as_deref(), Some(name));
            continue;
        }
        assert_eq!(got.as_deref(), Some(name), "{name}");
    }
    // A key that is not plain is named by a fixed word.
    let mut v = honoured();
    v["HostConfig"]["a b\n"] = json!(1);
    assert_eq!(
        unhonoured(&plan(), &v, &image()).as_deref(),
        Some("unknown:HostConfig.unprintable")
    );
}

#[test]
fn every_field_the_runner_does_not_compare_says_why() {
    let fields = match expected(&plan(), &id(), &image()) {
        Ok(f) => f,
        Err(e) => panic!("{e}"),
    };
    fn walk(fields: &[Field], ignored: &mut Vec<&'static str>) {
        for field in fields {
            match &field.want {
                Want::Ignored(why) => {
                    assert!(why.len() > 20, "{}: {why}", field.key);
                    ignored.push(field.key);
                }
                Want::Fields(inner) => walk(inner, ignored),
                _ => {}
            }
        }
    }
    let mut ignored = Vec::new();
    walk(&fields, &mut ignored);
    ignored.sort_unstable();
    assert_eq!(
        ignored,
        [
            "Created",
            "Driver",
            "GraphDriver",
            "HostnamePath",
            "HostsPath",
            "ImageManifestDescriptor",
            "ResolvConfPath",
            "ShmSize",
            "State",
            "Storage"
        ]
    );
}

#[test]
fn only_the_created_container_s_own_id_is_acted_on() {
    let id = id();
    assert_eq!(created_id(format!("{id}\n").as_bytes()), Some(id.clone()));
    assert_eq!(created_id(b"probe-test-1\n"), None);
    assert_eq!(created_id(format!("WARNING: x\n{id}\n").as_bytes()), None);
    assert_eq!(created_id(b""), None);
    let made = json!({"Id": id, "Name": "/probe-test-1"});
    assert!(is_the_created(&made, &id, "probe-test-1"));
    assert!(!is_the_created(&made, &"b".repeat(64), "probe-test-1"));
    assert!(!is_the_created(&json!({"Id": id}), &id, "probe-test-1"));
    assert!(name_in_use(
        "Error response from daemon: Conflict. The container name \"/probe-test-1\" is already in use by container \"abc\"."
    ));
    assert!(!name_in_use("unknown flag: --pids-limit"));
    assert!(no_such_container("Error: No such container: abc"));
    assert!(!no_such_container("Cannot connect to the Docker daemon"));
    // The comparison holds the id and the name too.
    let mut v = honoured();
    v["Name"] = json!("probe-test-1");
    assert_eq!(
        unhonoured(&plan(), &v, &image()).as_deref(),
        Some("inspect")
    );
}

#[test]
fn a_refusal_or_a_warning_names_its_setting() {
    assert_eq!(
        refused_setting("unknown flag: --pids-limit"),
        Some("pids-limit")
    );
    assert_eq!(
        refused_setting("invalid argument \"x\" for \"--memory-swap\" flag"),
        Some("memory-swap")
    );
    assert_eq!(
        refused_setting("invalid value for --memory"),
        Some("memory")
    );
    assert_eq!(refused_setting("Cannot connect to the daemon"), None);
    assert!(image_missing(
        "Error response from daemon: No such image: local/x:y"
    ));
    assert_eq!(
        warned_setting(
            "WARNING: Your kernel does not support pids limit capabilities or the cgroup is not mounted. PIDs limit discarded."
        ),
        Some("pids-limit")
    );
    assert_eq!(
        warned_setting(
            "WARNING: Your kernel does not support swap limit capabilities or the cgroup is not mounted. Memory limited without swap."
        ),
        Some("memory-swap")
    );
    assert_eq!(
        warned_setting("WARNING: something new"),
        Some("runtime_warning")
    );
    assert_eq!(warned_setting("0123abcd\n"), None);
}
