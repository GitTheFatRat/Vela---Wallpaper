use std::io::Cursor;

use vela_core::ipc::{decode_frame, read_frame, IpcRequest, MAX_IPC_FRAME_BYTES};

#[test]
fn qa_r8_ipc_frame_fuzzer_rejects_zero_oversized_u32_max_utf8_and_unknown_enum() {
    // 1. Header len = 0 (empty JSON) -> Err (no panic).
    let zero_len = 0u32.to_le_bytes();
    assert!(decode_frame::<IpcRequest>(&zero_len).is_err());
    assert!(read_frame::<_, IpcRequest>(&mut Cursor::new(&zero_len)).is_err());

    // 2. Header len = MAX_IPC_FRAME_BYTES + 1 -> IpcFrameTooLarge (no allocation).
    let over = ((MAX_IPC_FRAME_BYTES + 1) as u32).to_le_bytes();
    assert!(decode_frame::<IpcRequest>(&over).is_err());
    assert!(read_frame::<_, IpcRequest>(&mut Cursor::new(&over)).is_err());

    // 3. Header len = u32::MAX (4 GiB) -> IpcFrameTooLarge immediately (no OOM/panic).
    let max_len = u32::MAX.to_le_bytes();
    assert!(decode_frame::<IpcRequest>(&max_len).is_err());
    assert!(read_frame::<_, IpcRequest>(&mut Cursor::new(&max_len)).is_err());

    // 4. Truncated JSON, invalid UTF-8 (0xFF 0xFE), unknown enum/field, raw NaN.
    for payload in [
        &b"{\"type\":\"pin"[..],
        &[0xFF, 0xFE, 0xFD, 0xFC][..],
        &b"{\"type\":\"does_not_exist\",\"data\":1}"[..],
        &b"{\"type\":\"set_master_volume\",\"data\":NaN}"[..],
    ] {
        let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(payload);
        assert!(decode_frame::<IpcRequest>(&frame).is_err());
        assert!(read_frame::<_, IpcRequest>(&mut Cursor::new(&frame)).is_err());
    }
}
