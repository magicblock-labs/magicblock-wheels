extern crate alloc;

use pinocchio::Address;
use wheels::{
    enum_layout, fixed_offset_layout,
    layout::{
        Decodable, Encodable, FixedSizeLayout, LayoutBounds, LayoutPlacement, PrefixDecodable,
    },
    variable_offset_layout, DataLayoutError,
};

#[repr(align(8))]
struct Aligned<const N: usize>([u8; N]);

#[enum_layout(buffer_offset = 0)]
#[derive(Debug)]
enum Switch {
    On,
    Off,
}

#[test]
fn unit_variants_use_one_byte() {
    assert_eq!(Switch::DATA_LEN, 1);
    assert_eq!(Switch::FIXED_DATA_LEN, Some(1));
    assert_eq!(Switch::Off.encoded_len(), Ok(1));
    assert_eq!(Switch::On.encode().unwrap(), &[0]);
    assert_eq!(Switch::BUFFER_OFFSET, Some(0));
    let bytes = Aligned([1, 1]);
    assert_eq!(Switch::Off.encode().unwrap(), &[1]);
    assert_eq!(
        Switch::decode(&bytes.0[1..]).unwrap_err(),
        DataLayoutError::InvalidBufferOffset
    );
    let switch: Switch = Switch::decode(&bytes.0[..1]).unwrap();
    assert!(matches!(switch, Switch::Off));
    let (switch, rest) = Switch::decode_prefix(&bytes.0).unwrap();
    assert!(matches!(switch, Switch::Off));
    assert_eq!(rest, &bytes.0[1..]);
    assert_eq!(
        Switch::On.encode_to(&mut []).unwrap_err(),
        DataLayoutError::OutputBufferTooSmall
    );
}

#[test]
fn length_discriminator_uses_the_width_of_a_struct_wrapping_an_enum() {
    #[variable_offset_layout(buffer_offset = 0)]
    struct Header {
        state: Switch,
    }

    #[enum_layout(buffer_offset = 0, discriminator = len)]
    enum Frame {
        Empty,
        WithHeader(Header),
    }

    assert_eq!(Header::DATA_LEN_RANGE, (1, 1));
    assert_eq!(Header::FIXED_DATA_LEN, Some(1));
    assert_eq!(Frame::FIXED_DATA_LEN, None);
    let mut bytes = Aligned([0; 1]);
    assert_eq!(Frame::Empty.encode().unwrap(), []);
    assert!(matches!(Frame::decode(&bytes.0[..0]), Ok(FrameView::Empty)));
    let frame = Frame::WithHeader(Header { state: Switch::Off });
    assert!(frame.encode_to(&mut bytes.0).unwrap().is_empty());
    assert_eq!(bytes.0, [1]);
    let FrameView::WithHeader(header) = Frame::decode(&bytes.0).unwrap() else {
        panic!("expected WithHeader")
    };
    assert!(matches!(header.state(), Switch::Off));
}

#[test]
fn unit_enum_preserves_the_alignment_of_a_following_vector() {
    #[variable_offset_layout(buffer_offset = 7)]
    struct Record {
        version: u8,
        switch: Switch,
        #[flexible = 1]
        samples: Vec<u16>,
    }

    let record = Record {
        version: 3,
        switch: Switch::Off,
        samples: vec![42],
    };
    let mut bytes = Aligned([0; 12]);
    let frame = &mut bytes.0[7..];
    assert!(record.encode_to(frame).unwrap().is_empty());
    assert_eq!(frame, &[3, 1, 1, 42, 0]);
    // The first sample is at byte 10, three bytes into the frame.
    let view = Record::decode(frame).unwrap();
    assert!(matches!(view.switch(), Switch::Off));
    assert_eq!(view.samples(), &[42]);
}

#[test]
fn tagged_prefix_preserves_the_offset_of_counted_rows() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Stamp {
        time: u64,
    }

    #[enum_layout(buffer_offset = any)]
    enum Prefix {
        Empty,
        Timestamp(Stamp),
    }

    #[variable_offset_layout(buffer_offset = 2)]
    struct Row {
        samples: [u16; 8],
    }

    #[variable_offset_layout(buffer_offset = 0)]
    struct Batch {
        prefix: Prefix,
        #[flexible = 1]
        #[element_size = fixed]
        rows: Vec<Row>,
    }

    assert_eq!(Row::DATA_LEN, 16);
    for (prefix, start) in [
        (Prefix::Empty, 2),
        (Prefix::Timestamp(Stamp { time: 9 }), 10),
    ] {
        let batch = Batch {
            prefix,
            rows: vec![Row { samples: [3; 8] }, Row { samples: [7; 8] }],
        };
        let mut bytes = Aligned([0; 42]);
        let frame = &mut bytes.0[..start + 2 * Row::DATA_LEN];
        assert!(batch.encode_to(frame).unwrap().is_empty());
        assert_eq!(frame[start - 1], 2);
        let view = Batch::decode(frame).unwrap();
        let rows = view.rows();
        for (index, value) in [3, 7].into_iter().enumerate() {
            let row = rows.get(index).unwrap();
            assert_eq!(row.samples(), &[value; 8]);
            assert_eq!(
                row.bytes().as_ptr(),
                frame[start + index * Row::DATA_LEN..].as_ptr()
            );
        }
    }
}

#[test]
fn child_placement_accounts_for_the_tag() {
    #[variable_offset_layout(buffer_offset = 2)]
    struct AtTwo {
        value: u8,
    }

    #[enum_layout(buffer_offset = 1)]
    enum Positioned {
        Value(AtTwo),
    }

    #[variable_offset_layout(buffer_offset = 0)]
    struct AlignedCommand {
        prefix: Switch,
        action: Positioned,
    }

    assert_eq!(Positioned::BUFFER_OFFSET, Some(1));
    let bytes = Aligned([0, 0, 42, 0]);
    let view = AlignedCommand::decode(&bytes.0[..3]).unwrap();
    let PositionedView::Value(args) = view.action();
    assert_eq!(args.value(), 42);
    assert_eq!(
        Positioned::decode(&bytes.0[2..]).unwrap_err(),
        DataLayoutError::InvalidBufferOffset
    );
    let value = AlignedCommand {
        prefix: Switch::On,
        action: Positioned::Value(AtTwo { value: 42 }),
    };
    assert_eq!(value.encode().unwrap(), &bytes.0[..3]);
}

#[fixed_offset_layout(buffer_offset = 2)]
struct Flag {
    mode: Option<u8>,
}

#[test]
fn length_selects_a_variant_before_validating_its_payload() {
    #[enum_layout(buffer_offset = 2, discriminator = len)]
    enum FlagRecord {
        Empty,
        Set(Flag),
    }

    assert_eq!(Flag::DATA_LEN, 2);
    let record = FlagRecord::Set(Flag { mode: Some(6) });
    // With `discriminator = len`, the two-byte frame selects `Set`. The `1` marks `Some`.
    assert_eq!(record.encode().unwrap(), &[1, 6]);
    assert_eq!(FlagRecord::BUFFER_OFFSET, Some(2));
    let mut bytes = Aligned([0, 0, 1, 6]);
    let FlagRecordView::Set(flag) = FlagRecord::decode(&bytes.0[2..]).unwrap() else {
        panic!()
    };
    assert_eq!(flag.mode(), Some(6));
    assert_eq!(FlagRecord::Empty.encode().unwrap(), &[]);
    assert!(matches!(
        FlagRecord::decode(&bytes.0[2..2]),
        Ok(FlagRecordView::Empty)
    ));
    assert_eq!(
        FlagRecord::decode(&bytes.0[1..1]).unwrap_err(),
        DataLayoutError::InvalidBufferOffset
    );
    bytes.0[2] = 2;
    assert_eq!(
        FlagRecord::decode(&bytes.0[2..]).unwrap_err(),
        DataLayoutError::InvalidOptionTag
    );
}

#[test]
fn tagged_flag_record_writes_the_enum_tag_before_the_option_tag() {
    // The tag at offset 1 places the same `Flag` payload at its required offset 2.
    #[enum_layout(buffer_offset = 1, discriminator = tag)]
    enum FlagRecord {
        Empty,
        Set(Flag),
    }

    let record = FlagRecord::Set(Flag { mode: Some(6) });
    let mut bytes = Aligned([0; 4]);
    let frame = &mut bytes.0[1..];
    record.encode_to(frame).unwrap();
    // The first `1` selects `Set`. The second marks `Some`.
    assert_eq!(frame, &[1, 1, 6]);
    let FlagRecordView::Set(flag) = FlagRecord::decode(frame).unwrap() else {
        panic!("expected Set")
    };
    assert_eq!(flag.mode(), Some(6));
    assert_eq!(FlagRecord::Empty.encode().unwrap(), &[0]);
}

#[variable_offset_layout(buffer_offset = any)]
struct IndexedCloseArgs {
    escrow_index: u8,
}

#[test]
fn length_discriminator_accepts_a_tagged_payload_with_one_width() {
    #[enum_layout(buffer_offset = any)]
    enum Access {
        Read(IndexedCloseArgs),
        Write(IndexedCloseArgs),
    }

    #[enum_layout(buffer_offset = any, discriminator = len)]
    enum Frame {
        Empty,
        Request(Access),
    }

    assert_eq!(Access::FIXED_DATA_LEN, Some(2));
    assert_eq!(Frame::Empty.encode().unwrap(), []);
    assert!(matches!(Frame::decode(&[]), Ok(FrameView::Empty)));
    assert_eq!(
        Access::Read(IndexedCloseArgs { escrow_index: 7 }).encoded_len(),
        Ok(2)
    );
    let bytes = Frame::Request(Access::Write(IndexedCloseArgs { escrow_index: 7 }))
        .encode()
        .unwrap();
    assert_eq!(bytes, [1, 7]);
    let FrameView::Request(AccessView::Write(args)) = Frame::decode(&bytes).unwrap() else {
        panic!("expected Write")
    };
    assert_eq!(args.escrow_index(), 7);
}

#[test]
fn tag_at_offset_seven_places_its_payload_at_zero() {
    #[enum_layout(discriminator = tag, buffer_offset = 7)]
    enum Request {
        Switch(Switch),
        Indexed(IndexedCloseArgs),
    }

    assert_eq!(Request::BUFFER_OFFSET, Some(7));
    let mut bytes = Aligned([0; 9]);
    Request::Switch(Switch::On)
        .encode_to(&mut bytes.0[7..])
        .unwrap();
    assert!(matches!(
        Request::decode(&bytes.0[7..]),
        Ok(RequestView::Switch(Switch::On))
    ));

    Request::Indexed(IndexedCloseArgs { escrow_index: 5 })
        .encode_to(&mut bytes.0[7..])
        .unwrap();
    let RequestView::Indexed(args) = Request::decode(&bytes.0[7..]).unwrap() else {
        panic!("expected Indexed")
    };
    assert_eq!(args.escrow_index(), 5);
}

#[test]
fn inline_payloads_inherit_placement_and_borrow_the_original_bytes() {
    #[enum_layout(buffer_offset = 7)]
    enum Message {
        #[fixed_offset_layout]
        Reserved {
            #[capacity = 2]
            items: Vec<u8>,
        },
        #[variable_offset_layout]
        Batch {
            #[flexible = 1]
            items: Vec<u8>,
        },
        #[variable_offset_layout]
        Empty {},
    }

    assert_eq!(MessageReserved::BUFFER_OFFSET, Some(0));
    assert_eq!(MessageBatch::BUFFER_OFFSET, Some(0));
    assert_eq!(MessageReserved::DATA_LEN, 3);
    assert_eq!(MessageBatch::DATA_LEN_RANGE, (1, 256));
    assert_eq!(MessageEmpty::DATA_LEN, 0);
    let mut input = Aligned([0xff; 12]);
    let out = &mut input.0[7..];
    assert_eq!(
        Message::Reserved { items: vec![0; 3] }.encode_to(out),
        Err(DataLayoutError::LengthExceedsCapacity)
    );
    assert_eq!(
        Message::Batch {
            items: vec![0; 256]
        }
        .encoded_len(),
        Err(DataLayoutError::LengthExceedsCapacity)
    );
    for (value, wire) in [
        (Message::Reserved { items: vec![9] }, &[0, 1, 9, 0][..]),
        (Message::Batch { items: vec![9] }, &[1, 1, 9][..]),
        (Message::Empty {}, &[2][..]),
    ] {
        assert_eq!(value.encoded_len().unwrap(), wire.len());
        let end = value.encode_to(out).unwrap().as_ptr();
        assert_eq!(&out[..wire.len()], wire);
        let (view, rest) = Message::decode_prefix(out).unwrap();
        assert_eq!(rest.as_ptr(), end);
        let payload = match view {
            MessageView::Empty(args) => args.bytes(),
            MessageView::Reserved(args) => {
                let args: MessageReservedView<'_> = args;
                assert_eq!(args.items(), &[9]);
                args.bytes()
            }
            MessageView::Batch(args) => {
                let args: MessageBatchView<'_> = args;
                assert_eq!(args.items(), &[9]);
                args.bytes()
            }
        };
        assert_eq!(payload, &wire[1..]);
        assert_eq!(payload.as_ptr(), out[1..].as_ptr());
    }
}

#[test]
fn length_discriminator_keeps_the_inline_payload_at_the_enum_offset() {
    #[enum_layout(buffer_offset = 7, discriminator = len)]
    enum Request {
        #[variable_offset_layout]
        Indexed { index: u8 },
    }
    assert_eq!(RequestIndexed::BUFFER_OFFSET, Some(7));
    assert_eq!(Request::DATA_LEN, 1);
    let value = Request::Indexed { index: 42 };
    assert_eq!(
        value.encode().unwrap(),
        RequestIndexed { index: 42 }.encode().unwrap()
    );
    let mut bytes = Aligned([0; 8]);
    let out = &mut bytes.0[7..];
    value.encode_to(out).unwrap();
    let RequestView::Indexed(index) = Request::decode(&out[..1]).unwrap();
    assert_eq!(index.index(), 42);
    assert_eq!(index.bytes().as_ptr(), out.as_ptr());
}

#[variable_offset_layout(buffer_offset = any)]
struct CountedBytes {
    #[flexible = 1]
    data: Vec<u8>,
}

#[enum_layout(buffer_offset = any)]
enum Action {
    Clear,
    Write(CountedBytes),
    Append(CountedBytes),
}

#[test]
fn tagged_payload_finds_the_next_field_and_preserves_the_suffix() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Command {
        flags: Option<u8>,
        action: Action,
        nonce: u16,
    }

    assert_eq!(Command::DATA_LEN_RANGE, (4, 261));
    for (action, wire) in [
        (
            Action::Write(CountedBytes { data: vec![8, 9] }),
            vec![1, 2, 8, 9],
        ),
        (Action::Clear, vec![0]),
        (Action::Append(CountedBytes { data: vec![] }), vec![2, 0]),
    ] {
        assert_eq!(action.encoded_len(), Ok(wire.len()));
        let mut out = vec![0xba; wire.len() + 1];
        assert_eq!(action.encode_to(&mut out).unwrap(), &[0xba]);
        assert_eq!(out[..wire.len()], wire);
        assert_eq!(Action::decode_prefix(&out).unwrap().1, &[0xba]);
        assert_eq!(
            Action::decode(&out).unwrap_err(),
            DataLayoutError::InvalidDataLength
        );

        let bytes = Command {
            flags: Some(1),
            action,
            nonce: 513,
        }
        .encode()
        .unwrap();
        assert_eq!(bytes, [&[1, 1][..], &wire, &[1, 2]].concat());
        let view = Command::decode(&bytes).unwrap();
        assert_eq!(view.flags(), Some(1));
        assert_eq!(view.nonce(), 513);
        match (wire[0], view.action()) {
            (1, ActionView::Write(args)) => assert_eq!(args.data(), &[8, 9]),
            (0, ActionView::Clear) => {}
            (2, ActionView::Append(args)) => assert!(args.data().is_empty()),
            _ => panic!("wrong action variant"),
        }
    }
    assert_eq!(
        Action::Write(CountedBytes { data: vec![0; 256] }).encoded_len(),
        Err(DataLayoutError::LengthExceedsCapacity)
    );
    assert_eq!(
        Action::decode(&[]).unwrap_err(),
        DataLayoutError::TruncatedPayload
    );
    assert_eq!(
        Action::decode(&[3]).unwrap_err(),
        DataLayoutError::InvalidEnumTag
    );
    assert_eq!(
        Action::decode(&[1, 2, 8]).unwrap_err(),
        CountedBytes::decode(&[2, 8]).unwrap_err()
    );
}

#[enum_layout(buffer_offset = any, discriminator = len)]
enum AsyncShuttleCloseArgs {
    Plain,
    Indexed(IndexedCloseArgs),
    #[fixed_offset_layout]
    Sponsored {
        validator: Address,
    },
    #[fixed_offset_layout]
    Stash {
        escrow_index: u8,
        user: Address,
        stash_bump: u8,
    },
}

#[test]
fn close_formats_are_selected_by_exact_payload_length() {
    use AsyncShuttleCloseArgs as Close;

    #[variable_offset_layout(buffer_offset = any)]
    struct CloseInstruction {
        opcode: u8,
        #[remainder]
        args: AsyncShuttleCloseArgs,
    }

    assert_eq!(IndexedCloseArgs::DATA_LEN, 1);
    assert_eq!(AsyncShuttleCloseArgsSponsored::DATA_LEN, 32);
    assert_eq!(AsyncShuttleCloseArgsStash::DATA_LEN, 34);
    assert_eq!(CloseInstruction::DATA_LEN_RANGE, (1, 35));

    let key = [42; 32];
    let stash = [&[3][..], &key, &[254]].concat();
    for (args, payload) in [
        (Close::Plain, vec![]),
        (
            Close::Indexed(IndexedCloseArgs { escrow_index: 7 }),
            vec![7],
        ),
        (
            Close::Sponsored {
                validator: Address::new_from_array(key),
            },
            key.to_vec(),
        ),
        (
            Close::Stash {
                escrow_index: 3,
                user: Address::new_from_array(key),
                stash_bump: 254,
            },
            stash,
        ),
    ] {
        assert_eq!(args.encoded_len().unwrap(), payload.len());
        assert_eq!(args.encode().unwrap(), payload);
        let instruction = CloseInstruction { opcode: 14, args };
        let bytes = instruction.encode().unwrap();
        assert_eq!(bytes[0], 14);
        assert_eq!(bytes[1..], payload);
        let decoded = CloseInstruction::decode(&bytes).unwrap();
        assert_eq!(decoded.opcode(), 14);
        match (instruction.args, decoded.args()) {
            (Close::Plain, AsyncShuttleCloseArgsView::Plain) => {}
            (Close::Indexed(_), AsyncShuttleCloseArgsView::Indexed(args)) => {
                assert_eq!(args.escrow_index(), 7)
            }
            (Close::Sponsored { .. }, AsyncShuttleCloseArgsView::Sponsored(args)) => {
                assert_eq!(args.validator().as_ref(), &key)
            }
            (Close::Stash { .. }, AsyncShuttleCloseArgsView::Stash(args)) => {
                assert_eq!((args.escrow_index(), args.stash_bump()), (3, 254));
                assert_eq!(args.user().as_ref(), &key);
                assert_eq!(args.bytes(), payload);
                assert_eq!(args.bytes().as_ptr(), bytes[1..].as_ptr());
            }
            _ => panic!("wrong close variant"),
        }
    }
    assert_eq!(
        Close::decode(&[0; 2]).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
    assert_eq!(
        CloseInstruction::decode(&[14; 34]).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
}

#[variable_offset_layout(buffer_offset = any)]
struct RemainderBytes {
    #[remainder]
    data: Vec<u8>,
}

#[enum_layout(buffer_offset = any, discriminator = tag)]
enum Framed {
    Idle,
    Close(AsyncShuttleCloseArgs),
    Read(CountedBytes),
    Raw(RemainderBytes),
    #[remainder]
    Data(Vec<u8>),
}

#[test]
fn remainder_variant_borrows_the_bytes_after_its_tag() {
    for (data, wire) in [(&[][..], &[4][..]), (&[8, 9], &[4, 8, 9][..])] {
        let value = Framed::Data(data.to_vec());
        assert_eq!(value.encoded_len().unwrap(), wire.len());
        assert_eq!(value.encode().unwrap(), wire);
        let mut out = vec![0xff; wire.len() + 1];
        assert_eq!(value.encode_to(&mut out).unwrap(), &[0xff]);
        assert_eq!(&out[..wire.len()], wire);
        assert_eq!(
            value.encode_to(&mut out[..wire.len() - 1]).unwrap_err(),
            DataLayoutError::OutputBufferTooSmall
        );

        let FramedView::Data(bytes) = Framed::decode(wire).unwrap() else {
            panic!("expected Data")
        };
        assert_eq!(bytes, data);
        assert_eq!(bytes.as_ptr(), wire[1..].as_ptr());
    }
}

#[test]
fn tagged_variant_reads_its_payloads_remainder_vec() {
    assert_eq!(RemainderBytes::DATA_LEN_RANGE, (0, usize::MAX));
    for (data, wire) in [(&[][..], &[3][..]), (&[8, 9], &[3, 8, 9])] {
        let encoded = Framed::Raw(RemainderBytes {
            data: data.to_vec(),
        })
        .encode()
        .unwrap();
        assert_eq!(encoded, wire);
        let FramedView::Raw(raw) = Framed::decode(wire).unwrap() else {
            panic!("expected Raw")
        };
        assert_eq!(raw.data(), data);
    }
}

#[test]
fn a_tagged_variant_can_use_its_exact_frame() {
    assert_eq!(Framed::Idle.encode().unwrap(), &[0]);
    assert!(matches!(
        Framed::decode(&[0, 7]),
        Err(DataLayoutError::InvalidDataLength)
    ));
    let counted = Framed::Read(CountedBytes { data: vec![8] })
        .encode()
        .unwrap();
    assert_eq!(counted, &[2, 1, 8]);
    let FramedView::Read(read) = Framed::decode(&counted).unwrap() else {
        panic!("expected Read")
    };
    assert_eq!(read.data(), &[8]);
    assert_eq!(
        Framed::decode(&[2, 1, 8, 9]).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
    let bytes = Framed::Close(AsyncShuttleCloseArgs::Indexed(IndexedCloseArgs {
        escrow_index: 2,
    }))
    .encode()
    .unwrap();
    assert_eq!(bytes, &[1, 2]);
    let FramedView::Close(AsyncShuttleCloseArgsView::Indexed(args)) =
        Framed::decode(&bytes).unwrap()
    else {
        panic!()
    };
    assert_eq!(args.escrow_index(), 2);
}

#[test]
fn nested_tagged_enums_inherit_their_payload_boundaries() {
    #[enum_layout(buffer_offset = any)]
    enum BatchAction {
        Run(Action),
    }
    #[enum_layout(buffer_offset = any)]
    enum BatchClose {
        Run(Framed),
    }

    let (BatchActionView::Run(ActionView::Clear), suffix) =
        BatchAction::decode_prefix(&[0, 0, 85]).unwrap()
    else {
        panic!("expected Clear")
    };
    assert_eq!(suffix, &[85]);
    assert_eq!(BatchAction::Run(Action::Clear).encode().unwrap(), &[0, 0]);

    let bytes = BatchClose::Run(Framed::Close(AsyncShuttleCloseArgs::Plain))
        .encode()
        .unwrap();
    assert_eq!(bytes, &[0, 1]);
    assert!(matches!(
        BatchClose::decode(&bytes),
        Ok(BatchCloseView::Run(FramedView::Close(
            AsyncShuttleCloseArgsView::Plain
        )))
    ));
    assert_eq!(
        BatchClose::decode(&[0, 1, 7, 8]).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
}
