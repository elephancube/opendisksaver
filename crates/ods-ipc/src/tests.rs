use std::io::{self, Cursor, Read, Write};
use std::sync::mpsc;
use std::thread;

use proptest::prelude::*;

use crate::*;

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// One direction of an in-memory pipe.
struct PipeWriter(mpsc::Sender<Vec<u8>>);
struct PipeReader {
    rx: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    pos: usize,
}

fn pipe() -> (PipeWriter, PipeReader) {
    let (tx, rx) = mpsc::channel();
    (
        PipeWriter(tx),
        PipeReader {
            rx,
            pending: Vec::new(),
            pos: 0,
        },
    )
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .send(buf.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.pending.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0), // sender dropped: EOF
            }
        }
        let n = buf.len().min(self.pending.len() - self.pos);
        buf[..n].copy_from_slice(&self.pending[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn record(frn: u64, names: &[(u64, &str)]) -> WireRecord {
    WireRecord {
        frn,
        is_dir: frn.is_multiple_of(2),
        attrs: 0x20,
        reparse_tag: 0,
        logical: frn.wrapping_mul(1234),
        allocated: frn.wrapping_mul(4096),
        created: 133_000_000_000_000_000,
        modified: 133_000_000_000_000_001,
        accessed: 133_000_000_000_000_002,
        link_count: names.len() as u32,
        ads_count: 1,
        ads_logical: 10,
        ads_allocated: 0,
        names: names
            .iter()
            .map(|(p, n)| WireName {
                parent_frn: *p,
                name: n.encode_utf16().collect(),
            })
            .collect(),
    }
}

fn encode<M: serde::Serialize>(msg: &M) -> Vec<u8> {
    postcard::to_stdvec(msg).unwrap()
}

/// Encodes a message as a complete frame (header + payload) without
/// validation, to build hostile inputs.
fn frame_of(payload: &[u8]) -> Vec<u8> {
    let mut v = (payload.len() as u32).to_le_bytes().to_vec();
    v.extend_from_slice(payload);
    v
}

fn read_server(bytes: Vec<u8>) -> MessageReader<Cursor<Vec<u8>>, ServerMsg> {
    MessageReader::new(Cursor::new(bytes))
}

const NONCE: Nonce = [7u8; NONCE_LEN];

fn all_server_msgs() -> Vec<ServerMsg> {
    vec![
        ServerMsg::HelloAck(HelloAck {
            magic: MAGIC,
            protocol_version: PROTOCOL_VERSION,
            helper_version: "0.1.0".into(),
            nonce: NONCE,
        }),
        ServerMsg::ScanStarted(ScanStarted {
            volume_serial: 0xDEAD_BEEF_0123_4567,
            bytes_per_cluster: 4096,
            bytes_per_record: 1024,
            records_total: 1_000_000,
        }),
        ServerMsg::RecordBatch(RecordBatch {
            records: vec![
                record(5, &[(5, ".")]),
                record(
                    77,
                    &[(5, "a.txt"), (90, "日本語のファイル名"), (u64::MAX, "x")],
                ),
                record(u64::MAX, &[]),
            ],
        }),
        ServerMsg::Progress(Progress {
            records_read: 10,
            records_total: 1_000_000,
        }),
        ServerMsg::Warning(Warning {
            kind: WarningKind::BadFixup,
            count: 3,
        }),
        ServerMsg::Error(RemoteError::new(ErrorKind::AccessDenied, "denied\r\n")),
        ServerMsg::Done(ScanStats {
            records_read: 1_000_000,
            records_sent: 3,
            records_skipped: 3,
            elapsed_ms: 1500,
        }),
    ]
}

fn all_client_msgs() -> Vec<ClientMsg> {
    vec![
        ClientMsg::Hello(Hello::new(NONCE)),
        ClientMsg::StartScan(StartScan {
            volume: VolumeSpec::DriveLetter(b'C'),
            options: ScanOptions::default(),
        }),
        ClientMsg::StartScan(StartScan {
            volume: VolumeSpec::Guid("0123abcd-0000-1111-2222-3333456789ef".into()),
            options: ScanOptions {
                progress_interval_records: 1,
            },
        }),
        ClientMsg::Cancel,
    ]
}

// ---------------------------------------------------------------------------
// round trips
// ---------------------------------------------------------------------------

#[test]
fn every_message_round_trips_through_frames() {
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    for m in all_server_msgs() {
        w.send(&m).unwrap();
    }
    let mut r = read_server(w.into_inner());
    for m in all_server_msgs() {
        assert_eq!(r.recv().unwrap().unwrap(), m);
    }
    assert!(r.recv().unwrap().is_none());

    let mut w = MessageWriter::<_, ClientMsg>::new(Vec::new());
    for m in all_client_msgs() {
        w.send(&m).unwrap();
    }
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(w.into_inner()));
    for m in all_client_msgs() {
        assert_eq!(r.recv().unwrap().unwrap(), m);
    }
    assert!(r.recv().unwrap().is_none());
}

#[test]
fn frame_header_is_little_endian_length() {
    let mut w = FrameWriter::new(Vec::new(), 100);
    w.write_frame(&[b"ab", b"c"]).unwrap();
    assert_eq!(w.into_inner(), vec![3, 0, 0, 0, b'a', b'b', b'c']);
}

#[test]
fn hello_layout_is_frozen() {
    // Variant 0, magic, varint version, 32 raw nonce bytes.
    let bytes = encode(&ClientMsg::Hello(Hello::new(NONCE)));
    let mut expected = vec![0u8];
    expected.extend_from_slice(&MAGIC);
    expected.push(PROTOCOL_VERSION as u8);
    expected.extend_from_slice(&NONCE);
    assert_eq!(bytes, expected);
    assert_eq!(
        encode(&all_server_msgs()[0])[0],
        0,
        "HelloAck must stay variant 0"
    );
}

#[test]
fn reader_reuses_buffer_across_frames() {
    let mut bytes = frame_of(&[1; 100]);
    bytes.extend(frame_of(&[2; 10]));
    let mut r = FrameReader::new(Cursor::new(bytes), 1000);
    assert_eq!(r.read_frame().unwrap().unwrap(), &[1; 100][..]);
    assert_eq!(r.read_frame().unwrap().unwrap(), &[2; 10][..]);
    assert!(r.read_frame().unwrap().is_none());
}

// ---------------------------------------------------------------------------
// framing errors
// ---------------------------------------------------------------------------

/// Reader that fails the test if the payload is read at all.
struct HeaderOnly(Cursor<Vec<u8>>);
impl Read for HeaderOnly {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(self.0.position() < 4, "payload must not be read");
        let n = buf.len().min(4 - self.0.position() as usize);
        self.0.read(&mut buf[..n])
    }
}

#[test]
fn oversized_frame_rejected_before_reading_payload() {
    let header = ((MAX_SERVER_FRAME_LEN + 1) as u32).to_le_bytes().to_vec();
    let mut r = MessageReader::<_, ServerMsg>::new(HeaderOnly(Cursor::new(header)));
    assert!(matches!(
        r.recv(),
        Err(ProtocolError::FrameTooLarge { len, max }) if len == MAX_SERVER_FRAME_LEN + 1 && max == MAX_SERVER_FRAME_LEN
    ));

    let header = u32::MAX.to_le_bytes().to_vec();
    let mut r = FrameReader::new(HeaderOnly(Cursor::new(header)), MAX_SERVER_FRAME_LEN);
    assert!(matches!(
        r.read_frame(),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

#[test]
fn client_frames_limited_to_4k() {
    let header = ((MAX_CLIENT_FRAME_LEN + 1) as u32).to_le_bytes().to_vec();
    let mut r = MessageReader::<_, ClientMsg>::new(HeaderOnly(Cursor::new(header)));
    assert!(matches!(r.recv(), Err(ProtocolError::FrameTooLarge { .. })));
}

#[test]
fn writer_refuses_oversized_frames() {
    let mut w = FrameWriter::new(Vec::new(), 4);
    assert!(matches!(
        w.write_frame(&[&[0; 5]]),
        Err(ProtocolError::FrameTooLarge { len: 5, max: 4 })
    ));
    assert!(matches!(w.write_frame(&[]), Err(ProtocolError::EmptyFrame)));
    assert!(w.into_inner().is_empty());

    // A client message that does not fit 4 KiB is refused at the sender.
    let mut w = MessageWriter::<_, ClientMsg>::new(Vec::new());
    let big = ClientMsg::StartScan(StartScan {
        volume: VolumeSpec::Guid("x".repeat(5000)),
        options: ScanOptions::default(),
    });
    assert!(w.send(&big).is_err());
}

#[test]
fn zero_length_frame_rejected() {
    let mut r = read_server(vec![0, 0, 0, 0]);
    assert!(matches!(r.recv(), Err(ProtocolError::EmptyFrame)));
}

#[test]
fn clean_eof_vs_truncated() {
    assert!(read_server(vec![]).recv().unwrap().is_none());
    assert!(matches!(
        read_server(vec![]).recv_required(),
        Err(ProtocolError::ConnectionClosed)
    ));
    assert!(matches!(
        read_server(vec![5, 0]).recv(),
        Err(ProtocolError::Truncated {
            expected: 4,
            got: 2
        })
    ));
    assert!(matches!(
        read_server(vec![5, 0, 0, 0, 1, 2]).recv(),
        Err(ProtocolError::Truncated {
            expected: 5,
            got: 2
        })
    ));
}

#[test]
fn garbage_and_trailing_bytes_rejected() {
    // Unknown variant.
    assert!(matches!(
        read_server(frame_of(&[99])).recv(),
        Err(ProtocolError::Decode(_))
    ));
    // Valid message followed by junk inside the same frame.
    let mut payload = encode(&ServerMsg::Warning(Warning {
        kind: WarningKind::Other,
        count: 1,
    }));
    payload.push(0);
    assert!(matches!(
        read_server(frame_of(&payload)).recv(),
        Err(ProtocolError::TrailingBytes(1))
    ));
    // bool must be 0 or 1.
    let mut payload = encode(&ServerMsg::RecordBatch(RecordBatch {
        records: vec![record(1, &[])],
    }));
    let bool_pos = 3; // variant, len, frn(1) -> is_dir
    payload[bool_pos] = 2;
    assert!(read_server(frame_of(&payload)).recv().is_err());
}

#[test]
fn caps_enforced_while_decoding() {
    // Batch announcing more records than allowed, with no data.
    let mut payload = vec![RECORD_BATCH_VARIANT_FOR_TEST];
    payload.extend(varint((MAX_RECORDS_PER_BATCH + 1) as u64));
    assert!(matches!(
        decode::<ServerMsg>(&payload),
        Err(ProtocolError::Decode(_))
    ));

    // Empty batch.
    let payload = vec![RECORD_BATCH_VARIANT_FOR_TEST, 0];
    assert!(matches!(
        decode::<ServerMsg>(&payload),
        Err(ProtocolError::InvalidField { .. })
    ));

    // Name longer than 255 units.
    let mut rec = record(1, &[(5, "a")]);
    rec.names[0].name = vec![b'a' as u16; MAX_NAME_UNITS + 1];
    let payload = encode(&ServerMsg::RecordBatch(RecordBatch { records: vec![rec] }));
    assert!(matches!(
        decode::<ServerMsg>(&payload),
        Err(ProtocolError::Decode(_))
    ));

    // Empty name.
    let mut rec = record(1, &[(5, "a")]);
    rec.names[0].name.clear();
    let payload = encode(&ServerMsg::RecordBatch(RecordBatch { records: vec![rec] }));
    assert!(matches!(
        decode::<ServerMsg>(&payload),
        Err(ProtocolError::InvalidField { .. })
    ));

    // Too many names.
    let mut rec = record(1, &[]);
    rec.names = vec![
        WireName {
            parent_frn: 5,
            name: vec![65],
        };
        MAX_NAMES_PER_RECORD + 1
    ];
    let payload = encode(&ServerMsg::RecordBatch(RecordBatch { records: vec![rec] }));
    assert!(matches!(
        decode::<ServerMsg>(&payload),
        Err(ProtocolError::Decode(_))
    ));

    // Overlong strings.
    let ack = ServerMsg::HelloAck(HelloAck {
        magic: MAGIC,
        protocol_version: 1,
        helper_version: "v".repeat(MAX_HELPER_VERSION_LEN + 1),
        nonce: NONCE,
    });
    assert!(matches!(
        decode::<ServerMsg>(&encode(&ack)),
        Err(ProtocolError::LimitExceeded { .. })
    ));
    let err = ServerMsg::Error(RemoteError {
        kind: ErrorKind::Io,
        detail: "d".repeat(MAX_ERROR_DETAIL_LEN + 1),
    });
    assert!(matches!(
        decode::<ServerMsg>(&encode(&err)),
        Err(ProtocolError::LimitExceeded { .. })
    ));
}

const RECORD_BATCH_VARIANT_FOR_TEST: u8 = 2;

fn varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

#[test]
fn remote_error_new_sanitizes_detail() {
    let e = RemoteError::new(ErrorKind::Io, "line1\r\nline2\x07\r\n");
    assert_eq!(e.detail, "line1  line2");
    let e = RemoteError::new(ErrorKind::Io, &"あ".repeat(MAX_ERROR_DETAIL_LEN));
    assert!(e.detail.len() <= MAX_ERROR_DETAIL_LEN);
    assert!(decode::<ServerMsg>(&encode(&ServerMsg::Error(e))).is_ok());
}

// ---------------------------------------------------------------------------
// volume spec
// ---------------------------------------------------------------------------

#[test]
fn volume_spec_parsing_and_validation() {
    let guid = "0123abcd-0000-1111-2222-3333456789EF";
    assert_eq!(
        VolumeSpec::parse("c:").unwrap(),
        VolumeSpec::DriveLetter(b'C')
    );
    assert_eq!(
        VolumeSpec::parse(r"D:\").unwrap(),
        VolumeSpec::DriveLetter(b'D')
    );
    let spec = VolumeSpec::parse(&format!(r"\\?\Volume{{{guid}}}\")).unwrap();
    assert_eq!(spec, VolumeSpec::Guid(guid.into()));
    assert_eq!(spec.device_path(), format!(r"\\?\Volume{{{guid}}}"));
    assert_eq!(VolumeSpec::DriveLetter(b'E').device_path(), r"\\.\E:");

    for bad in [
        "",
        "C",
        "1:",
        r"C:\Windows",
        r"\\.\PhysicalDrive0",
        r"\\?\Volume{0123abcd-0000-1111-2222-3333456789E}\",
        r"\\?\Volume{0123abcd-0000-1111-2222-3333456789EFF}",
        r"\\?\Volume{0123abcd00000-1111-2222-3333456789EF}",
        r"\\?\Volume{0123abcd-0000-1111-2222-3333456789EG}",
        r"\\?\GLOBALROOT\Device\Harddisk0",
    ] {
        assert!(VolumeSpec::parse(bad).is_err(), "{bad:?} must be rejected");
    }
    assert!(VolumeSpec::DriveLetter(b'c').validate().is_err());
    assert!(VolumeSpec::DriveLetter(b'\\').validate().is_err());
    assert!(VolumeSpec::Guid(r"..\..\x".into()).validate().is_err());

    // A hostile UI sending an unvalidated spec is rejected by the helper.
    let msg = ClientMsg::StartScan(StartScan {
        volume: VolumeSpec::Guid("../../PhysicalDrive0".into()),
        options: ScanOptions::default(),
    });
    let mut bytes = frame_of(&encode(&msg));
    bytes.splice(
        0..0,
        frame_of(&encode(&ClientMsg::Hello(Hello::new(NONCE)))),
    );
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(bytes));
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    server_handshake(&mut r, &mut w, Some(&NONCE), "t").unwrap();
    assert!(matches!(
        server_await_start(&mut r),
        Err(ProtocolError::InvalidField {
            field: "volume",
            ..
        })
    ));
}

#[test]
fn scan_options_are_clamped() {
    let o = ScanOptions {
        progress_interval_records: 0,
    };
    assert_eq!(
        o.effective_progress_interval(),
        ScanOptions::MIN_PROGRESS_INTERVAL
    );
    let o = ScanOptions {
        progress_interval_records: u32::MAX,
    };
    assert_eq!(
        o.effective_progress_interval(),
        ScanOptions::MAX_PROGRESS_INTERVAL
    );
}

// ---------------------------------------------------------------------------
// handshake
// ---------------------------------------------------------------------------

/// Runs `server` on a thread connected to `client` through in-memory pipes.
fn connect<C, S, CR, SR>(client: C, server: S) -> (CR, SR)
where
    C: FnOnce(
        &mut MessageReader<PipeReader, ServerMsg>,
        &mut MessageWriter<PipeWriter, ClientMsg>,
    ) -> CR,
    S: FnOnce(
            &mut MessageReader<PipeReader, ClientMsg>,
            &mut MessageWriter<PipeWriter, ServerMsg>,
        ) -> SR
        + Send
        + 'static,
    SR: Send + 'static,
{
    let (c2s_w, c2s_r) = pipe();
    let (s2c_w, s2c_r) = pipe();
    let server = thread::spawn(move || {
        let mut r = MessageReader::new(c2s_r);
        let mut w = MessageWriter::new(s2c_w);
        server(&mut r, &mut w)
        // r and w drop here: the client sees EOF.
    });
    let mut r = MessageReader::new(s2c_r);
    let mut w = MessageWriter::new(c2s_w);
    let cr = client(&mut r, &mut w);
    drop(w);
    (cr, server.join().unwrap())
}

#[test]
fn handshake_success_and_full_scan() {
    let (client, server) = connect(
        |r, w| {
            let ack = client_handshake(r, w, &NONCE)?;
            assert_eq!(ack.helper_version, "1.2.3");
            client_start_scan(
                w,
                StartScan {
                    volume: VolumeSpec::DriveLetter(b'C'),
                    options: ScanOptions::default(),
                },
            )?;
            let mut tracker = ScanTracker::new(ClientLimits::default());
            let mut records = Vec::new();
            loop {
                let Some(msg) = r.recv()? else {
                    tracker.on_eof()?;
                    break;
                };
                let flow = tracker.on_message(&msg)?;
                if let ServerMsg::RecordBatch(b) = msg {
                    records.extend(b.records);
                }
                if flow == ScanFlow::Finished {
                    break;
                }
            }
            assert_eq!(tracker.warnings(), 2);
            Ok::<_, ProtocolError>(records)
        },
        |r, w| {
            let nonce = server_handshake(r, w, Some(&NONCE), "1.2.3")?;
            assert_eq!(nonce, NONCE);
            let StartRequest::Start(req) = server_await_start(r)? else {
                panic!("expected start");
            };
            assert_eq!(req.volume, VolumeSpec::DriveLetter(b'C'));
            w.send(&ServerMsg::ScanStarted(ScanStarted {
                volume_serial: 1,
                bytes_per_cluster: 4096,
                bytes_per_record: 1024,
                records_total: 1000,
            }))?;
            let mut batch = BatchWriter::with_target(64);
            for i in 0..100 {
                batch.push(&record(i, &[(5, "file.bin")]), w)?;
            }
            w.send(&ServerMsg::Warning(Warning {
                kind: WarningKind::CorruptRecord,
                count: 2,
            }))?;
            w.send(&ServerMsg::Progress(Progress {
                records_read: 500,
                records_total: 1000,
            }))?;
            batch.flush(w)?;
            w.send(&ServerMsg::Done(ScanStats {
                records_read: 1000,
                records_sent: batch.records_sent(),
                records_skipped: 2,
                elapsed_ms: 1,
            }))?;
            // The client closes its write side after Done.
            assert_eq!(server_next_control(r)?, Control::Disconnected);
            Ok::<_, ProtocolError>(())
        },
    );
    server.unwrap();
    let records = client.unwrap();
    assert_eq!(records.len(), 100);
    assert!(records.iter().enumerate().all(|(i, r)| r.frn == i as u64));
}

#[test]
fn handshake_version_mismatch_both_sides() {
    // Server is newer than the client: the server answers, both fail.
    let mut hello = Hello::new(NONCE);
    hello.protocol_version = PROTOCOL_VERSION + 1;
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(
        &ClientMsg::Hello(hello),
    ))));
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    assert!(matches!(
        server_handshake(&mut r, &mut w, None, "x"),
        Err(ProtocolError::VersionMismatch { remote, .. }) if remote == PROTOCOL_VERSION + 1
    ));
    // The server still sent a HelloAck carrying its own version.
    let ack = read_server(w.into_inner()).recv().unwrap().unwrap();
    assert!(matches!(ack, ServerMsg::HelloAck(a) if a.protocol_version == PROTOCOL_VERSION));

    // Client receives an ack with another version.
    let ack = ServerMsg::HelloAck(HelloAck {
        magic: MAGIC,
        protocol_version: PROTOCOL_VERSION + 7,
        helper_version: String::new(),
        nonce: NONCE,
    });
    let mut r = read_server(frame_of(&encode(&ack)));
    let mut w = MessageWriter::<_, ClientMsg>::new(Vec::new());
    assert!(matches!(
        client_handshake(&mut r, &mut w, &NONCE),
        Err(ProtocolError::VersionMismatch { .. })
    ));
}

#[test]
fn handshake_nonce_mismatch_both_sides() {
    // Server expected another nonce: no answer is sent.
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(
        &ClientMsg::Hello(Hello::new([1; 32])),
    ))));
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    assert!(matches!(
        server_handshake(&mut r, &mut w, Some(&NONCE), "x"),
        Err(ProtocolError::NonceMismatch)
    ));
    assert!(w.into_inner().is_empty());

    // Client gets a wrong echo.
    let mut wrong = NONCE;
    wrong[31] ^= 1;
    let ack = ServerMsg::HelloAck(HelloAck {
        magic: MAGIC,
        protocol_version: PROTOCOL_VERSION,
        helper_version: String::new(),
        nonce: wrong,
    });
    let mut r = read_server(frame_of(&encode(&ack)));
    let mut w = MessageWriter::<_, ClientMsg>::new(Vec::new());
    assert!(matches!(
        client_handshake(&mut r, &mut w, &NONCE),
        Err(ProtocolError::NonceMismatch)
    ));
}

#[test]
fn handshake_bad_magic_and_out_of_order() {
    let ack = ServerMsg::HelloAck(HelloAck {
        magic: *b"NOTODS!!",
        protocol_version: PROTOCOL_VERSION,
        helper_version: String::new(),
        nonce: NONCE,
    });
    let mut w = MessageWriter::<_, ClientMsg>::new(Vec::new());
    assert!(matches!(
        client_handshake(&mut read_server(frame_of(&encode(&ack))), &mut w, &NONCE),
        Err(ProtocolError::BadMagic)
    ));

    // Server skips the ack and starts streaming.
    let started = &all_server_msgs()[1];
    assert!(matches!(
        client_handshake(&mut read_server(frame_of(&encode(started))), &mut w, &NONCE),
        Err(ProtocolError::UnexpectedMessage {
            got: "ScanStarted",
            ..
        })
    ));
    // Server hangs up during the handshake.
    assert!(matches!(
        client_handshake(&mut read_server(vec![]), &mut w, &NONCE),
        Err(ProtocolError::ConnectionClosed)
    ));

    // Client sends StartScan before Hello.
    let start = &all_client_msgs()[1];
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(start))));
    let mut sw = MessageWriter::<_, ServerMsg>::new(Vec::new());
    assert!(matches!(
        server_handshake(&mut r, &mut sw, None, "x"),
        Err(ProtocolError::UnexpectedMessage {
            got: "StartScan",
            ..
        })
    ));

    // Second Hello after the handshake.
    let hello = frame_of(&encode(&ClientMsg::Hello(Hello::new(NONCE))));
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new([hello.clone(), hello].concat()));
    server_handshake(&mut r, &mut sw, None, "x").unwrap();
    assert!(matches!(
        server_await_start(&mut r),
        Err(ProtocolError::UnexpectedMessage { got: "Hello", .. })
    ));

    // StartScan while scanning.
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(start))));
    assert!(server_next_control(&mut r).is_err());
    let mut r =
        MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(&ClientMsg::Cancel))));
    assert_eq!(server_next_control(&mut r).unwrap(), Control::Cancel);
    let mut r =
        MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(&ClientMsg::Cancel))));
    assert_eq!(server_await_start(&mut r).unwrap(), StartRequest::Cancelled);
}

#[test]
fn server_handshake_truncates_long_helper_version() {
    let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(frame_of(&encode(
        &ClientMsg::Hello(Hello::new(NONCE)),
    ))));
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    server_handshake(&mut r, &mut w, None, &"é".repeat(100)).unwrap();
    let Some(ServerMsg::HelloAck(a)) = read_server(w.into_inner()).recv().unwrap() else {
        panic!("expected ack");
    };
    assert_eq!(a.helper_version.len(), MAX_HELPER_VERSION_LEN);
}

// ---------------------------------------------------------------------------
// scan tracker
// ---------------------------------------------------------------------------

fn started(total: u64) -> ServerMsg {
    ServerMsg::ScanStarted(ScanStarted {
        volume_serial: 1,
        bytes_per_cluster: 4096,
        bytes_per_record: 1024,
        records_total: total,
    })
}

fn batch(n: u64) -> ServerMsg {
    ServerMsg::RecordBatch(RecordBatch {
        records: (0..n).map(|i| record(i, &[])).collect(),
    })
}

fn done(sent: u64) -> ServerMsg {
    ServerMsg::Done(ScanStats {
        records_read: 0,
        records_sent: sent,
        records_skipped: 0,
        elapsed_ms: 0,
    })
}

#[test]
fn tracker_rejects_out_of_order_and_inconsistent_messages() {
    let new = || ScanTracker::new(ClientLimits::default());

    // Records before ScanStarted.
    assert!(new().on_message(&batch(1)).is_err());
    // Done before ScanStarted.
    assert!(new().on_message(&done(0)).is_err());
    // Error before ScanStarted is fine and terminal.
    let mut t = new();
    let err = ServerMsg::Error(RemoteError::new(ErrorKind::NotNtfs, ""));
    assert_eq!(t.on_message(&err).unwrap(), ScanFlow::Finished);
    assert!(
        t.on_message(&batch(1)).is_err(),
        "nothing after a terminal message"
    );
    t.on_eof().unwrap();

    // Second ScanStarted / HelloAck mid-stream.
    let mut t = new();
    t.on_message(&started(10)).unwrap();
    assert!(t.clone().on_message(&started(10)).is_err());
    assert!(t.clone().on_message(&all_server_msgs()[0]).is_err());

    // More records than MFT slots.
    let mut t = new();
    t.on_message(&started(3)).unwrap();
    t.on_message(&batch(3)).unwrap();
    assert!(t.on_message(&batch(1)).is_err());

    // Per-scan cap.
    let mut t = ScanTracker::new(ClientLimits { max_records: 2 });
    t.on_message(&started(100)).unwrap();
    assert!(matches!(
        t.on_message(&batch(3)),
        Err(ProtocolError::LimitExceeded { .. })
    ));

    // Progress must be monotonic and consistent.
    let mut t = new();
    t.on_message(&started(100)).unwrap();
    let p = |read, total| {
        ServerMsg::Progress(Progress {
            records_read: read,
            records_total: total,
        })
    };
    t.on_message(&p(50, 100)).unwrap();
    assert!(t.clone().on_message(&p(40, 100)).is_err());
    assert!(t.clone().on_message(&p(101, 100)).is_err());
    assert!(t.clone().on_message(&p(60, 200)).is_err());

    // Done must account for every record.
    let mut t = new();
    t.on_message(&started(100)).unwrap();
    t.on_message(&batch(5)).unwrap();
    assert!(t.clone().on_message(&done(6)).is_err());
    assert!(t.clone().on_message(&done(4)).is_err());
    // EOF before Done.
    assert!(matches!(t.on_eof(), Err(ProtocolError::ConnectionClosed)));
    assert_eq!(t.on_message(&done(5)).unwrap(), ScanFlow::Finished);
    assert!(t.on_message(&done(5)).is_err());

    // Zero cluster size.
    let mut bad = ScanStarted {
        volume_serial: 0,
        bytes_per_cluster: 0,
        bytes_per_record: 1024,
        records_total: 1,
    };
    assert!(new().on_message(&ServerMsg::ScanStarted(bad)).is_err());
    bad.bytes_per_cluster = 4096;
    bad.bytes_per_record = 0;
    assert!(new().on_message(&ServerMsg::ScanStarted(bad)).is_err());
}

#[test]
fn cancel_flow() {
    let (client, server) = connect(
        |r, w| {
            client_handshake(r, w, &NONCE)?;
            client_start_scan(
                w,
                StartScan {
                    volume: VolumeSpec::DriveLetter(b'D'),
                    options: ScanOptions::default(),
                },
            )?;
            let mut t = ScanTracker::new(ClientLimits::default());
            assert_eq!(t.on_message(&r.recv_required()?)?, ScanFlow::Continue);
            w.send(&ClientMsg::Cancel)?;
            let msg = r.recv_required()?;
            assert_eq!(t.on_message(&msg)?, ScanFlow::Finished);
            Ok::<_, ProtocolError>(msg)
        },
        |r, w| {
            server_handshake(r, w, None, "x")?;
            assert!(matches!(server_await_start(r)?, StartRequest::Start(_)));
            w.send(&started(10))?;
            assert_eq!(server_next_control(r)?, Control::Cancel);
            w.send(&ServerMsg::Error(RemoteError::new(
                ErrorKind::Cancelled,
                "",
            )))?;
            Ok::<_, ProtocolError>(())
        },
    );
    server.unwrap();
    assert!(matches!(
        client.unwrap(),
        ServerMsg::Error(RemoteError {
            kind: ErrorKind::Cancelled,
            ..
        })
    ));
}

// ---------------------------------------------------------------------------
// batch writer
// ---------------------------------------------------------------------------

fn frames(bytes: Vec<u8>) -> Vec<Vec<u8>> {
    let mut r = FrameReader::new(Cursor::new(bytes), MAX_SERVER_FRAME_LEN);
    let mut out = Vec::new();
    while let Some(f) = r.read_frame().unwrap() {
        out.push(f.to_vec());
    }
    out
}

#[test]
fn batch_matches_postcard_encoding() {
    let recs: Vec<_> = (0..300)
        .map(|i| record(i, &[(5, "name"), (6, "長い名前")]))
        .collect();
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    let mut b = BatchWriter::new();
    for r in &recs {
        b.push(r, &mut w).unwrap();
    }
    assert_eq!(b.pending(), 300);
    b.flush(&mut w).unwrap();
    b.flush(&mut w).unwrap(); // no-op
    let f = frames(w.into_inner());
    assert_eq!(f.len(), 1);
    let expected = encode(&ServerMsg::RecordBatch(RecordBatch {
        records: recs.clone(),
    }));
    assert_eq!(f[0], expected);
    assert_eq!(f[0][0], RECORD_BATCH_VARIANT_FOR_TEST);
    assert_eq!(b.records_sent(), 300);
}

#[test]
fn batch_writer_splits_by_size_and_count() {
    // Size-based split.
    let rec = record(1, &[(5, &"n".repeat(200))]);
    let one = encode(&rec).len();
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    let mut b = BatchWriter::with_target(one * 10);
    for _ in 0..95 {
        b.push(&rec, &mut w).unwrap();
    }
    b.flush(&mut w).unwrap();
    let f = frames(w.into_inner());
    let counts: Vec<usize> = f
        .iter()
        .map(|p| match decode::<ServerMsg>(p).unwrap() {
            ServerMsg::RecordBatch(b) => b.records.len(),
            _ => panic!(),
        })
        .collect();
    assert_eq!(counts, [10, 10, 10, 10, 10, 10, 10, 10, 10, 5]);
    assert!(f.iter().all(|p| p.len() <= one * 10 + 4));

    // Count-based split with tiny records.
    let rec = record(1, &[]);
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    let mut b = BatchWriter::with_target(MAX_BATCH_TARGET);
    for _ in 0..MAX_RECORDS_PER_BATCH + 1 {
        b.push(&rec, &mut w).unwrap();
    }
    assert_eq!(b.pending(), 1);
    b.flush(&mut w).unwrap();
    assert_eq!(b.records_sent(), MAX_RECORDS_PER_BATCH as u64 + 1);
    assert_eq!(frames(w.into_inner()).len(), 2);
}

fn worst_case_record() -> WireRecord {
    let mut rec = record(u64::MAX, &[]);
    rec.attrs = u32::MAX;
    rec.reparse_tag = u32::MAX;
    rec.link_count = u32::MAX;
    rec.ads_count = u32::MAX;
    rec.names = vec![
        WireName {
            parent_frn: u64::MAX,
            name: vec![u16::MAX; MAX_NAME_UNITS],
        };
        MAX_NAMES_PER_RECORD
    ];
    rec
}

#[test]
fn worst_case_record_fits_after_a_full_batch() {
    let big = worst_case_record();
    assert!(encode(&big).len() <= MAX_RECORD_WIRE_LEN);
    let small = record(1, &[(5, "x")]);
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    let mut b = BatchWriter::with_target(usize::MAX); // clamped
    // Fill close to the target, then push the biggest possible record.
    let mut size = 0;
    while size + encode(&small).len() <= MAX_BATCH_TARGET {
        b.push(&small, &mut w).unwrap();
        size += encode(&small).len();
    }
    b.push(&big, &mut w).unwrap();
    b.push(&big, &mut w).unwrap();
    b.flush(&mut w).unwrap();
    let f = frames(w.into_inner());
    assert!(f.len() >= 2);
    for p in &f {
        assert!(p.len() <= MAX_SERVER_FRAME_LEN);
        decode::<ServerMsg>(p).unwrap();
    }
}

#[test]
fn batch_writer_rejects_invalid_record_and_stays_usable() {
    let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
    let mut b = BatchWriter::new();
    let mut bad = worst_case_record();
    bad.names.push(bad.names[0].clone());
    assert!(matches!(
        b.push(&bad, &mut w),
        Err(ProtocolError::LimitExceeded { .. })
    ));
    let mut bad = record(1, &[(5, "x")]);
    bad.names[0].name = vec![1; MAX_NAME_UNITS + 1];
    assert!(b.push(&bad, &mut w).is_err());
    b.push(&record(1, &[(5, "ok")]), &mut w).unwrap();
    b.flush(&mut w).unwrap();
    assert_eq!(b.records_sent(), 1);
    assert_eq!(frames(w.into_inner()).len(), 1);
}

// ---------------------------------------------------------------------------
// property tests
// ---------------------------------------------------------------------------

fn arb_record() -> impl Strategy<Value = WireRecord> {
    let name = (
        any::<u64>(),
        prop::collection::vec(any::<u16>(), 1..=MAX_NAME_UNITS),
    )
        .prop_map(|(parent_frn, name)| WireName { parent_frn, name });
    (
        (
            any::<u64>(),
            any::<bool>(),
            any::<u32>(),
            any::<u32>(),
            any::<u64>(),
            any::<u64>(),
            any::<u64>(),
        ),
        (
            any::<u64>(),
            any::<u64>(),
            any::<u32>(),
            any::<u32>(),
            any::<u64>(),
            any::<u64>(),
        ),
        prop::collection::vec(name, 0..4),
    )
        .prop_map(
            |(
                (frn, is_dir, attrs, reparse_tag, logical, allocated, created),
                (modified, accessed, link_count, ads_count, ads_logical, ads_allocated),
                names,
            )| WireRecord {
                frn,
                is_dir,
                attrs,
                reparse_tag,
                logical,
                allocated,
                created,
                modified,
                accessed,
                link_count,
                ads_count,
                ads_logical,
                ads_allocated,
                names,
            },
        )
}

proptest! {
    #[test]
    fn decoding_arbitrary_bytes_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode::<ServerMsg>(&bytes);
        let _ = decode::<ClientMsg>(&bytes);
        // Also as a raw stream of frames.
        let mut r = read_server(bytes.clone());
        while let Ok(Some(_)) = r.recv() {}
        let mut r = MessageReader::<_, ClientMsg>::new(Cursor::new(bytes));
        while let Ok(Some(_)) = r.recv() {}
    }

    #[test]
    fn mutated_valid_frames_never_panic(
        idx in 0usize..7,
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
    ) {
        let mut bytes = encode(&all_server_msgs()[idx]);
        for (i, v) in flips {
            let i = i.index(bytes.len());
            bytes[i] = v;
        }
        let _ = decode::<ServerMsg>(&bytes);
    }

    #[test]
    fn records_round_trip_through_batches(
        recs in prop::collection::vec(arb_record(), 1..40),
        target in 1usize..4096,
    ) {
        let mut w = MessageWriter::<_, ServerMsg>::new(Vec::new());
        let mut b = BatchWriter::with_target(target);
        for r in &recs {
            b.push(r, &mut w).unwrap();
        }
        b.flush(&mut w).unwrap();
        let mut out = Vec::new();
        for p in frames(w.into_inner()) {
            match decode::<ServerMsg>(&p).unwrap() {
                ServerMsg::RecordBatch(batch) => out.extend(batch.records),
                other => panic!("unexpected {other:?}"),
            }
        }
        prop_assert_eq!(out, recs);
    }
}
