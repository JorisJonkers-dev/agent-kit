use super::*;

fn fs_only(handled: u64) -> RulesetAttr {
    RulesetAttr {
        handled_access_fs: handled,
        ..RulesetAttr::default()
    }
}

fn confined(ports: Option<Vec<u16>>) -> Policy {
    Policy {
        reads: Some(crate::Reads::default()),
        connect_ports: ports,
        ..Policy::default()
    }
}

fn os(code: i32) -> io::Result<i64> {
    Err(io::Error::from_raw_os_error(code))
}

#[test]
fn a_recent_enough_abi_passes() {
    assert_eq!(abi_from(Ok(3)), Ok(3));
    assert_eq!(abi_from(Ok(7)), Ok(7));
}

#[test]
fn an_old_abi_is_refused_with_the_version_and_what_is_needed() {
    let message = abi_from(Ok(2)).unwrap_err();
    assert!(
        message.contains("ABI 2 is too old") && message.contains("ABI 3"),
        "{message}"
    );
}

#[test]
fn a_kernel_without_landlock_is_refused() {
    assert!(abi_from(os(libc::ENOSYS))
        .unwrap_err()
        .contains("no Landlock"));
}

#[test]
fn a_kernel_with_landlock_disabled_is_refused() {
    assert!(abi_from(os(libc::EOPNOTSUPP))
        .unwrap_err()
        .contains("disabled"));
}

#[test]
fn any_other_query_error_is_reported() {
    assert!(abi_from(os(libc::EPERM))
        .unwrap_err()
        .starts_with("cannot query Landlock"));
}

#[test]
fn the_real_kernel_answers_the_abi_query() {
    assert!(abi_from(Sys::version()).is_ok());
}

#[test]
fn bad_arguments_come_back_as_os_errors() {
    assert!(Sys::create(&fs_only(!0)).is_err());
    assert_eq!(
        Sys::add(-1, HANDLED, -1).unwrap_err().raw_os_error(),
        Some(libc::EBADF)
    );
    // Fails on the descriptor, after the (harmless) no-new-privileges flag.
    assert_eq!(
        Sys::restrict(-1).unwrap_err().raw_os_error(),
        Some(libc::EBADF)
    );
}

#[test]
fn a_path_that_cannot_be_opened_is_named() {
    let policy = Policy {
        dirs: vec!["/nonexistent/agent-launcher".into()],
        files: vec![],
        ..Policy::default()
    };
    let message = Landlock.prepare(&policy).err().unwrap();
    assert!(message.contains("/nonexistent/agent-launcher"), "{message}");
}

#[test]
fn a_directory_right_on_a_file_is_refused_by_the_kernel() {
    let policy = Policy {
        dirs: vec!["/dev/null".into()],
        files: vec![],
        ..Policy::default()
    };
    let message = Landlock.prepare(&policy).err().unwrap();
    assert!(
        message.contains("cannot grant writable access to /dev/null"),
        "{message}"
    );
}

#[test]
fn a_prepared_limit_restricts_nothing_in_this_process() {
    let granted =
        std::env::temp_dir().join(format!("agent-launcher-granted-{}", std::process::id()));
    fs::create_dir_all(&granted).unwrap();
    let policy = Policy {
        dirs: vec![granted.clone()],
        files: vec!["/dev/null".into()],
        ..Policy::default()
    };
    let _armed = Landlock.prepare(&policy).unwrap();
    let probe = std::env::temp_dir().join(format!("agent-launcher-probe-{}", std::process::id()));
    fs::write(&probe, "x").unwrap();
    fs::remove_file(&probe).unwrap();
    fs::remove_dir(&granted).unwrap();
}

#[test]
fn arming_with_something_that_is_not_a_ruleset_fails_and_restricts_nothing() {
    let not_a_ruleset = Ruleset(OwnedFd::from(fs::File::open("/dev/null").unwrap()));
    assert!(not_a_ruleset.arm().is_err());
}

#[test]
fn a_ruleset_the_kernel_refuses_is_reported() {
    let message = build(&Policy::default(), fs_only(!0)).err().unwrap();
    assert!(
        message.starts_with("cannot create the Landlock ruleset"),
        "{message}"
    );
}

#[test]
fn landlock_cannot_keep_the_employer_roots_unreadable_and_says_so() {
    let policy = Policy {
        read_denied: vec!["/srv/employer".into()],
        ..Policy::default()
    };
    let message = Landlock.prepare(&policy).err().unwrap();
    assert!(message.contains("cannot deny reads"), "{message}");
}

#[test]
fn a_write_limit_handles_only_the_write_rights() {
    for abi in [3, 4, 6, 9, 11] {
        assert_eq!(handled_for(&Policy::default(), abi), Ok(fs_only(HANDLED)), "{abi}");
    }
}

#[test]
fn a_confinement_also_handles_reads_and_execution_and_what_the_kernel_adds() {
    let at = |abi| handled_for(&confined(None), abi).unwrap();
    assert_eq!(at(3), fs_only(HANDLED | READ | EXECUTE));
    let scoped = SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL;
    assert_eq!(at(6), RulesetAttr { scoped, ..fs_only(HANDLED | READ | EXECUTE) });
    assert_eq!(at(9), RulesetAttr { scoped, ..fs_only(HANDLED | READ | EXECUTE | RESOLVE_UNIX) });
}

#[test]
fn signalling_its_own_process_group_needs_no_rule_because_the_signal_scope_already_holds_it() {
    let mut asked = confined(None);
    asked.signal_group = true;
    // The ruleset is the same one: `SCOPE_SIGNAL` denies a signal outside the confinement's own domain, and the
    // group of a confined command holds nothing else.
    for abi in [3, 4, 6, 9, 10, 11] {
        assert_eq!(handled_for(&asked, abi), handled_for(&confined(None), abi), "ABI {abi}");
    }
    assert!(Landlock.prepare(&asked).is_ok());
}

#[test]
fn a_network_limit_handles_tcp_connect_and_bind_and_needs_abi_4() {
    let message = handled_for(&confined(Some(vec![443])), 3).unwrap_err();
    assert!(message.contains("ABI 3 cannot limit the network") && message.contains("ABI 4"), "{message}");
    let attr = handled_for(&confined(Some(vec![443])), 4).unwrap();
    assert_eq!(attr.handled_access_net, NET_BIND_TCP | NET_CONNECT_TCP);
}

#[test]
fn from_abi_10_the_network_limit_also_limits_udp() {
    let attr = handled_for(&confined(Some(vec![443])), 10).unwrap();
    assert_eq!(attr.handled_access_net, NET_BIND_TCP | NET_CONNECT_TCP | NET_BIND_UDP | NET_CONNECT_SEND_UDP);
    // Without a network limit, UDP is left alone at any ABI.
    assert_eq!(handled_for(&confined(None), 10).unwrap().handled_access_net, 0);
}

#[test]
fn the_network_rules_are_the_tcp_ports_and_where_handled_udp_to_dns_and_the_ephemeral_source() {
    let policy = confined(Some(vec![443, 8080]));
    let tcp = RulesetAttr { handled_access_net: NET_BIND_TCP | NET_CONNECT_TCP, ..RulesetAttr::default() };
    assert_eq!(net_rules(&policy, &tcp), vec![(NET_CONNECT_TCP, 443), (NET_CONNECT_TCP, 8080)]);
    let both = handled_for(&policy, 10).unwrap();
    assert_eq!(
        net_rules(&policy, &both),
        vec![(NET_CONNECT_TCP, 443), (NET_CONNECT_TCP, 8080), (NET_CONNECT_SEND_UDP, 53), (NET_BIND_UDP, 0)]
    );
    assert!(net_rules(&confined(None), &RulesetAttr::default()).is_empty());
}

#[test]
fn a_refusal_names_what_it_could_not_allow() {
    assert_eq!(net_name(NET_CONNECT_TCP), "TCP connections");
    assert_eq!(net_name(NET_CONNECT_SEND_UDP), "UDP datagrams");
}

#[test]
fn a_port_the_ruleset_does_not_handle_is_refused_by_the_kernel() {
    let message = build(&confined(Some(vec![443])), fs_only(HANDLED)).err().unwrap();
    assert!(message.starts_with("cannot allow TCP connections to port 443"), "{message}");
}

#[test]
fn a_confinement_grants_files_and_directories_and_names_one_it_cannot_open() {
    let policy = Policy {
        dirs: vec![std::env::temp_dir()],
        files: vec!["/dev/null".into()],
        reads: Some(crate::Reads {
            read: vec!["/dev/urandom".into(), std::env::temp_dir()],
            run: vec!["/dev/null".into(), "/".into()],
        }),
        connect_ports: Some(vec![443]),
        ..Policy::default()
    };
    assert!(Landlock.prepare(&policy).is_ok());
    let missing = Policy {
        reads: Some(crate::Reads {
            read: vec!["/nonexistent/agent-launcher-read".into()],
            run: vec![],
        }),
        ..Policy::default()
    };
    let message = Landlock.prepare(&missing).err().unwrap();
    assert!(message.contains("cannot open readable path /nonexistent/agent-launcher-read"), "{message}");
}

#[test]
fn loopback_at_any_port_is_refused_because_landlock_cannot_name_a_port_chosen_at_run_time() {
    let policy = Policy { loopback: true, ..confined(Some(vec![443])) };
    for abi in [3, 4, 10] {
        let message = handled_for(&policy, abi).unwrap_err();
        assert!(message.contains("--net-loopback cannot be held by Landlock"), "{message}");
    }
}

#[test]
fn no_network_is_refused_below_the_abi_that_limits_tcp_udp_unix_sockets_and_signals() {
    for abi in [4, 6, 9] {
        let message = handled_for(&confined(Some(Vec::new())), abi).unwrap_err();
        assert!(message.contains("cannot hold --no-network") && message.contains("ABI 10"), "{abi}: {message}");
    }
    let attr = handled_for(&confined(Some(Vec::new())), 10).unwrap();
    assert_eq!(attr.handled_access_net, NET_BIND_TCP | NET_CONNECT_TCP | NET_BIND_UDP | NET_CONNECT_SEND_UDP);
    assert_ne!(attr.handled_access_fs & RESOLVE_UNIX, 0);
    assert_eq!(attr.scoped, SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL);
}

#[test]
fn no_network_grants_no_udp_not_even_dns() {
    let policy = confined(Some(Vec::new()));
    let attr = handled_for(&policy, 10).unwrap();
    assert!(net_rules(&policy, &attr).is_empty());
}

#[test]
fn a_confinement_cannot_keep_a_file_unwritable_inside_a_grant_and_says_so() {
    let mut policy = confined(None);
    policy.guarded = vec![std::path::PathBuf::from("/tmp/.git")];
    let message = Landlock.prepare(&policy).err().unwrap();
    assert!(message.contains("--deny-write") && message.contains("macOS"), "{message}");
}
