use std::{error::Error, io, io::Cursor};

use rdp_use_protocol::{
    CanonicalTarget, InputAction, RecordingDetail, Rect, TrajectoryCapture, TrajectoryEvent,
    TrajectoryMetadata, TrajectoryPayload,
    frame::{compute_dirty_bbox, crop_rgba},
    ipc::{read_message, write_message},
};

#[test]
fn canonical_targets_fence_aliases_and_reject_extra_uri_fields() -> Result<(), Box<dyn Error>> {
    let target = CanonicalTarget::parse("direct-rdp://VM.Example.:03389")?;
    assert_eq!(
        target,
        CanonicalTarget::parse("direct-rdp://vm.example:3389")?
    );
    assert_eq!(target.direct_rdp_endpoint(), Some(("vm.example", 3389)));
    let ip = CanonicalTarget::parse("direct-rdp://[2001:0DB8:0::1]:3389")?;
    assert_eq!(ip.direct_rdp_endpoint(), Some(("2001:db8::1", 3389)));
    for invalid in [
        "direct-rdp://vm:0",
        "direct-rdp://vm:65536",
        "direct-rdp://owner@vm:3389",
        "direct-rdp://vm:3389/extra",
        "direct-rdp://vm:3389?token=sensitive",
        "direct-rdp://2001:db8::1:3389",
        "avd-devbox://org/../box",
    ] {
        assert!(
            CanonicalTarget::parse(invalid).is_err(),
            "accepted {invalid}"
        );
    }
    Ok(())
}

#[test]
fn dirty_bbox_accounts_for_alpha_and_separate_rows() -> Result<(), Box<dyn Error>> {
    let before = [0; 4 * 5 * 3];
    assert_eq!(compute_dirty_bbox(&before, &before, 5, 3)?, None);
    let mut after = before;
    after[15] = 42; // alpha of (3, 0)
    after[44] = 17; // red of (1, 2)
    let bbox = Rect {
        x: 1,
        y: 0,
        width: 3,
        height: 3,
    };
    assert_eq!(compute_dirty_bbox(&before, &after, 5, 3)?, Some(bbox));
    let cropped = crop_rgba(&after, 5, 3, bbox)?;
    let mut expected = [0; 4 * 3 * 3];
    expected[11] = 42;
    expected[24] = 17;
    assert_eq!(cropped.as_slice(), &expected);
    assert!(
        crop_rgba(
            &before,
            5,
            3,
            Rect {
                x: u32::MAX,
                ..bbox
            }
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn metadata_recordings_drop_all_payload_fields_before_serializing() -> Result<(), Box<dyn Error>> {
    let metadata = TrajectoryMetadata {
        seq: 1,
        timestamp_ms: 0,
        op: "desktop_input".to_owned(),
        caller: "operator".to_owned(),
        target_id: CanonicalTarget::parse("direct-rdp://vm:3389")?,
        generation: 1,
        request_id: None,
        duration_ms: 1,
        outcome: "completed".to_owned(),
        summary: "input delivered".to_owned(),
        click: None,
        crop: None,
    };
    let payload = TrajectoryPayload {
        frame_ref: Some("private-frame".to_owned()),
        actions: vec![InputAction::Type {
            text: "typed-secret".to_owned(),
        }],
        clipboard_text: Some("clipboard-secret".to_owned()),
        request: Some(serde_json::json!({ "args": ["argument-secret"] })),
        response: Some(serde_json::json!({ "name": "private-window" })),
    };
    let full = TrajectoryEvent::new(
        metadata.clone(),
        RecordingDetail::Full,
        TrajectoryCapture::Available(payload.clone()),
    );
    let full_json = serde_json::to_value(&full)?;
    assert_eq!(full_json["actions"][0]["text"], "typed-secret");
    assert_eq!(serde_json::from_value::<TrajectoryEvent>(full_json)?, full);

    let withheld = TrajectoryEvent::new(
        metadata,
        RecordingDetail::default(),
        TrajectoryCapture::Available(payload),
    );
    let withheld_json = serde_json::to_value(withheld)?;
    assert_eq!(withheld_json["payloadStatus"], "withheld");
    for field in [
        "frameRef",
        "actions",
        "clipboardText",
        "request",
        "response",
    ] {
        assert!(withheld_json.get(field).is_none(), "serialized {field}");
    }
    Ok(())
}

#[test]
fn ipc_rejects_overlong_or_truncated_lines_without_consuming_the_stream() -> io::Result<()> {
    let mut bytes = Vec::new();
    write_message(&mut bytes, &123_u32, 3)?;
    write_message(&mut bytes, &4_u32, 3)?;
    let mut reader = Cursor::new(bytes);
    assert_eq!(read_message::<u32>(&mut reader, 3)?, Some(123));
    assert_eq!(read_message::<u32>(&mut reader, 3)?, Some(4));
    assert_eq!(read_message::<u32>(&mut reader, 3)?, None);

    let mut overlong = Cursor::new(b"123456789\n");
    assert_eq!(
        read_message::<u32>(&mut overlong, 3)
            .err()
            .map(|err| err.kind()),
        Some(io::ErrorKind::InvalidData)
    );
    assert_eq!(overlong.position(), 4);
    let mut truncated = Cursor::new(b"123");
    assert_eq!(
        read_message::<u32>(&mut truncated, 3)
            .err()
            .map(|err| err.kind()),
        Some(io::ErrorKind::UnexpectedEof)
    );
    Ok(())
}

#[test]
fn dvc_request_validation_enforces_version_digests_and_bounds() {
    use rdp_use_protocol::dvc::{
        DVC_PROTOCOL_VERSION, DvcErrorCode, DvcOp, DvcRequest, FileEncoding, MAX_FILE_SLICE_BYTES,
        validate_request,
    };

    let valid_sha = "a".repeat(64);
    let ok = DvcRequest {
        version: DVC_PROTOCOL_VERSION,
        channel_epoch: 1,
        request_id: "req-1".into(),
        caller: "agent:omp".into(),
        op: DvcOp::UpdateActivate {
            expected_sha256: valid_sha.clone(),
            expected_bytes: 1024,
        },
    };
    assert!(validate_request(&ok).is_ok());

    let bad_digest = DvcRequest {
        op: DvcOp::UpdateActivate {
            expected_sha256: "not-a-sha256".into(),
            expected_bytes: 1024,
        },
        ..ok.clone()
    };
    assert_eq!(
        validate_request(&bad_digest).unwrap_err().0,
        DvcErrorCode::InvalidRequest
    );

    let bad_slice = DvcRequest {
        op: DvcOp::FileRead {
            path: "C:\\test.txt".into(),
            offset: 0,
            max_bytes: (MAX_FILE_SLICE_BYTES + 1) as u32,
            encoding: FileEncoding::Utf8,
        },
        ..ok.clone()
    };
    assert_eq!(
        validate_request(&bad_slice).unwrap_err().0,
        DvcErrorCode::InvalidRequest
    );

    let bad_version = DvcRequest { version: 99, ..ok };
    assert_eq!(
        validate_request(&bad_version).unwrap_err().0,
        DvcErrorCode::Unsupported
    );
}
