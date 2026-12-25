//! Security regressions for the ACP server: TCP authentication and bind
//! policy, and session-id validation (path traversal via `session/delete`).

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use crate::cli::Cli;
    use crate::config::Config;
    use crate::extras::acp::{
        AuthFailure, DEFAULT_ACP_PORT, DeadlineReader, TcpEndpoint, authenticate_peer,
        constant_time_eq, is_loopback_host, resolve_tcp_endpoint, validate_session_id,
    };

    fn cli_with_host(host: Option<&str>, port: Option<u16>) -> Cli {
        Cli {
            acp_enabled: true,
            acp_host: host.map(Into::into),
            acp_port: port,
            ..Default::default()
        }
    }

    // --- session ids ---

    #[test]
    fn session_ids_we_generate_are_valid() {
        let id = uuid::Uuid::new_v4().to_string();
        assert!(validate_session_id(&id).is_ok());
        assert!(validate_session_id("my_session-01").is_ok());
    }

    #[test]
    fn traversal_and_separator_ids_are_rejected() {
        for bad in [
            "../../proj/package",
            "..",
            "a/b",
            "a\\b",
            "/etc/passwd",
            "abc.json",
            "with space",
            "nul\0byte",
            "unicodé",
            "",
        ] {
            assert!(
                validate_session_id(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn overlong_session_ids_are_rejected() {
        assert!(validate_session_id(&"a".repeat(128)).is_ok());
        assert!(validate_session_id(&"a".repeat(129)).is_err());
    }

    // --- loopback detection ---

    #[test]
    fn loopback_hosts_are_recognised() {
        for host in [
            "127.0.0.1",
            "127.0.0.2",
            "localhost",
            "LOCALHOST",
            "::1",
            "[::1]",
        ] {
            assert!(is_loopback_host(host), "{host} is loopback");
        }
        for host in ["0.0.0.0", "::", "[::]", "192.168.1.10", "example.com", ""] {
            assert!(!is_loopback_host(host), "{host} is not loopback");
        }
    }

    // --- endpoint resolution and bind policy ---

    #[test]
    fn no_host_anywhere_means_stdio() {
        let ep = resolve_tcp_endpoint(&cli_with_host(None, Some(9000)), &Config::default(), None);
        assert_eq!(ep, Ok(None));
    }

    #[test]
    fn config_host_and_port_are_fallbacks_for_the_cli_flags() {
        let cfg = Config {
            acp_host: Some("127.0.0.1".into()),
            acp_port: Some(9100),
            ..Default::default()
        };
        let ep = resolve_tcp_endpoint(&cli_with_host(None, None), &cfg, None)
            .unwrap()
            .unwrap();
        assert_eq!(ep.host, "127.0.0.1");
        assert_eq!(ep.port, 9100);

        // CLI flags win over the config.
        let ep = resolve_tcp_endpoint(&cli_with_host(Some("localhost"), Some(9200)), &cfg, None)
            .unwrap()
            .unwrap();
        assert_eq!(ep.host, "localhost");
        assert_eq!(ep.port, 9200);
    }

    #[test]
    fn default_port_applies_when_none_is_set() {
        let ep = resolve_tcp_endpoint(
            &cli_with_host(Some("127.0.0.1"), None),
            &Config::default(),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            ep,
            TcpEndpoint {
                host: "127.0.0.1".into(),
                port: DEFAULT_ACP_PORT,
                token: None,
            }
        );
    }

    #[test]
    fn non_loopback_bind_without_a_token_is_refused() {
        let err = resolve_tcp_endpoint(
            &cli_with_host(Some("0.0.0.0"), None),
            &Config::default(),
            None,
        )
        .unwrap_err();
        assert!(err.contains("0.0.0.0"));
        assert!(err.contains("ZEROSTACK_ACP_TOKEN"));

        // A blank token does not count.
        let cfg = Config {
            acp_token: Some("   ".into()),
            ..Default::default()
        };
        assert!(resolve_tcp_endpoint(&cli_with_host(Some("0.0.0.0"), None), &cfg, None).is_err());
    }

    #[test]
    fn non_loopback_bind_with_a_token_is_allowed() {
        let cfg = Config {
            acp_token: Some(" cfg-token ".into()),
            ..Default::default()
        };
        let ep = resolve_tcp_endpoint(&cli_with_host(Some("0.0.0.0"), None), &cfg, None)
            .unwrap()
            .unwrap();
        assert_eq!(ep.token.as_deref(), Some("cfg-token"));

        // The environment variable wins over the config key.
        let ep = resolve_tcp_endpoint(
            &cli_with_host(Some("0.0.0.0"), None),
            &cfg,
            Some("env-token".into()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(ep.token.as_deref(), Some("env-token"));
    }

    #[test]
    fn a_configured_token_is_kept_on_loopback_too() {
        let ep = resolve_tcp_endpoint(
            &cli_with_host(Some("127.0.0.1"), None),
            &Config::default(),
            Some("t".into()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(ep.token.as_deref(), Some("t"));
    }

    // --- handshake ---

    #[test]
    fn correct_token_line_authenticates_without_eating_the_stream() {
        let mut stream = Cursor::new(b"s3cret\n{\"jsonrpc\":\"2.0\"}".to_vec());
        assert_eq!(authenticate_peer(&mut stream, "s3cret"), Ok(()));
        let mut rest = String::new();
        stream.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "{\"jsonrpc\":\"2.0\"}");
    }

    #[test]
    fn crlf_terminated_token_line_is_accepted() {
        let mut stream = Cursor::new(b"s3cret\r\n".to_vec());
        assert_eq!(authenticate_peer(&mut stream, "s3cret"), Ok(()));
    }

    #[test]
    fn wrong_or_missing_token_is_rejected() {
        let cases: [(&[u8], AuthFailure); 5] = [
            (b"wrong\n", AuthFailure::BadToken),
            (b"s3cre\n", AuthFailure::BadToken),
            (b"s3cret2\n", AuthFailure::BadToken),
            (b"{\"jsonrpc\":\"2.0\"}\n", AuthFailure::BadToken),
            (b"s3cret", AuthFailure::Closed),
        ];
        for (input, expected) in cases {
            let mut stream = Cursor::new(input.to_vec());
            assert_eq!(authenticate_peer(&mut stream, "s3cret"), Err(expected));
        }
    }

    #[test]
    fn an_endless_auth_line_is_cut_off() {
        let mut stream = Cursor::new(vec![b'a'; 10_000]);
        assert_eq!(
            authenticate_peer(&mut stream, "s3cret"),
            Err(AuthFailure::LineTooLong)
        );
    }

    #[test]
    fn constant_time_eq_compares_exactly() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"ab", b"abc"));
        assert!(!constant_time_eq(b"abc\0", b"abc"));
    }

    // --- auth deadline ---

    /// A loopback pair: (server side, client side).
    fn tcp_pair() -> (std::net::TcpStream, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (server, client)
    }

    #[test]
    fn deadline_reader_authenticates_a_prompt_peer() {
        use std::io::Write;
        let (server, mut client) = tcp_pair();
        client.write_all(b"s3cret\n{\"jsonrpc\"").unwrap();

        let mut reader = DeadlineReader::new(&server, std::time::Duration::from_secs(5));
        assert_eq!(authenticate_peer(&mut reader, "s3cret"), Ok(()));
        // Nothing past the newline was consumed.
        let mut rest = [0u8; 10];
        reader.read_exact(&mut rest).unwrap();
        assert_eq!(&rest, b"{\"jsonrpc\"");
    }

    #[test]
    fn a_trickling_peer_is_cut_off_at_the_total_deadline() {
        use std::io::Write;
        let (server, mut client) = tcp_pair();
        // One byte every 100ms never trips a per-read timeout of 250ms, but
        // the whole line must arrive within 250ms.
        let writer = std::thread::spawn(move || {
            for b in b"s3cret-but-very-slow" {
                if client.write_all(&[*b]).is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });

        let start = std::time::Instant::now();
        let mut reader = DeadlineReader::new(&server, std::time::Duration::from_millis(250));
        assert_eq!(
            authenticate_peer(&mut reader, "s3cret-but-very-slow"),
            Err(AuthFailure::Closed)
        );
        assert!(start.elapsed() < std::time::Duration::from_millis(1500));
        drop(server);
        writer.join().unwrap();
    }

    #[test]
    fn a_silent_peer_times_out() {
        let (server, _client) = tcp_pair();
        let mut reader = DeadlineReader::new(&server, std::time::Duration::from_millis(100));
        assert_eq!(
            authenticate_peer(&mut reader, "token"),
            Err(AuthFailure::Closed)
        );
    }
}
