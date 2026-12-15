extern crate alloc;

use pinocchio::Address;
use wheels::{
    enum_layout, fixed_offset_layout,
    layout::{
        Decodable, Encodable, FixedSizeLayout, LayoutBounds, LayoutPlacement, PrefixDecodable,
    },
    variable_offset_layout, DataLayoutError,
};

#[variable_offset_layout(buffer_offset = any)]
struct IndexedCloseArgs {
    escrow_index: u8,
}

#[variable_offset_layout(buffer_offset = any)]
struct SponsoredCloseArgs {
    validator: Address,
}

#[variable_offset_layout(buffer_offset = any)]
struct IndexedStashCloseArgs {
    escrow_index: u8,
    user: Address,
    stash_bump: u8,
}

#[enum_layout(discriminator = len)]
enum AsyncShuttleCloseArgs {
    Plain,
    Indexed(IndexedCloseArgs),
    Sponsored(SponsoredCloseArgs),
    Stash(IndexedStashCloseArgs),
}

#[variable_offset_layout(buffer_offset = any)]
struct CloseInstruction {
    opcode: u8,
    #[remainder]
    args: AsyncShuttleCloseArgs,
}

#[test]
fn close_formats_are_selected_by_exact_payload_length() {
    use AsyncShuttleCloseArgs as Close;
    assert_eq!(IndexedCloseArgs::DATA_LEN, 1);
    assert_eq!(SponsoredCloseArgs::DATA_LEN, 32);
    assert_eq!(IndexedStashCloseArgs::DATA_LEN, 34);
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
            Close::Sponsored(SponsoredCloseArgs {
                validator: Address::new_from_array(key),
            }),
            key.to_vec(),
        ),
        (
            Close::Stash(IndexedStashCloseArgs {
                escrow_index: 3,
                user: Address::new_from_array(key),
                stash_bump: 254,
            }),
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
            (Close::Sponsored(_), AsyncShuttleCloseArgsView::Sponsored(args)) => {
                assert_eq!(args.validator().as_ref(), &key)
            }
            (Close::Stash(_), AsyncShuttleCloseArgsView::Stash(args)) => {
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
struct CountedBytes {
    #[flexible = 1]
    data: Vec<u8>,
}

#[enum_layout]
enum Action {
    #[tag = 17]
    Write(CountedBytes),
    #[tag = 3]
    Clear,
    #[tag = 231]
    Append(CountedBytes),
}

#[variable_offset_layout(buffer_offset = any)]
struct Command {
    flags: Option<u8>,
    action: Action,
    nonce: u16,
}

#[test]
fn tagged_payload_finds_the_next_field_and_preserves_the_suffix() {
    assert_eq!(Command::DATA_LEN_RANGE, (4, 261));
    for (action, wire) in [
        (
            Action::Write(CountedBytes { data: vec![8, 9] }),
            vec![17, 2, 8, 9],
        ),
        (Action::Clear, vec![3]),
        (Action::Append(CountedBytes { data: vec![] }), vec![231, 0]),
    ] {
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
            (17, ActionView::Write(args)) => assert_eq!(args.data(), &[8, 9]),
            (3, ActionView::Clear) => {}
            (231, ActionView::Append(args)) => assert!(args.data().is_empty()),
            _ => panic!("wrong action variant"),
        }
    }
    assert_eq!(
        Action::decode(&[]).unwrap_err(),
        DataLayoutError::TruncatedPayload
    );
    assert_eq!(
        Action::decode(&[0]).unwrap_err(),
        DataLayoutError::InvalidEnumTag
    );
    assert_eq!(
        Action::decode(&[17, 2, 8]).unwrap_err(),
        CountedBytes::decode(&[2, 8]).unwrap_err()
    );
}

#[fixed_offset_layout(buffer_offset = any)]
struct Flag {
    mode: Option<u8>,
}

#[enum_layout(discriminator = len)]
enum FlagRecord {
    Empty,
    Set(Flag),
}

#[test]
fn length_selects_a_variant_before_validating_its_payload() {
    assert_eq!(Flag::DATA_LEN, 2);
    let record = FlagRecord::Set(Flag { mode: Some(6) });
    assert_eq!(record.encode().unwrap(), &[1, 6]);
    let FlagRecordView::Set(flag) = FlagRecord::decode(&[1, 6]).unwrap() else {
        panic!()
    };
    assert_eq!(flag.mode(), Some(6));
    assert_eq!(FlagRecord::Empty.encode().unwrap(), &[]);
    assert_eq!(
        FlagRecord::decode(&[2, 6]).unwrap_err(),
        DataLayoutError::InvalidOptionTag
    );
}

#[enum_layout(discriminator = tag)]
enum Framed {
    #[tag = 4]
    #[remainder]
    Close(AsyncShuttleCloseArgs),
    #[tag = 0]
    Idle,
}

#[test]
fn a_tagged_variant_can_use_its_exact_frame() {
    assert_eq!(Framed::Idle.encode().unwrap(), &[0]);
    assert!(matches!(
        Framed::decode(&[0, 7]),
        Err(DataLayoutError::InvalidDataLength)
    ));
    let bytes = Framed::Close(AsyncShuttleCloseArgs::Indexed(IndexedCloseArgs {
        escrow_index: 2,
    }))
    .encode()
    .unwrap();
    assert_eq!(bytes, &[4, 2]);
    let FramedView::Close(AsyncShuttleCloseArgsView::Indexed(args)) =
        Framed::decode(&bytes).unwrap()
    else {
        panic!()
    };
    assert_eq!(args.escrow_index(), 2);
}

#[enum_layout]
enum Switch {
    #[tag = 7]
    On,
    #[tag = 5]
    Off,
}

#[test]
fn unit_variants_use_one_byte() {
    assert_eq!(Switch::DATA_LEN, 1);
    assert_eq!(Switch::FIXED_DATA_LEN, Some(1));
    assert_eq!(Switch::On.encode().unwrap(), &[7]);
    assert!(matches!(
        Switch::decode(&Switch::Off.encode().unwrap()),
        Ok(SwitchView::Off)
    ));
    assert_eq!(
        Switch::On.encode_to(&mut []).unwrap_err(),
        DataLayoutError::OutputBufferTooSmall
    );
}

#[variable_offset_layout(buffer_offset = 2)]
struct AtTwo {
    value: u8,
}

#[enum_layout]
enum Positioned {
    #[tag = 1]
    Value(AtTwo),
}

#[variable_offset_layout(buffer_offset = 0)]
struct AlignedCommand {
    prefix: u8,
    action: Positioned,
}

#[test]
fn child_placement_accounts_for_the_tag() {
    #[repr(align(8))]
    struct Aligned([u8; 4]);
    assert_eq!(Positioned::BUFFER_OFFSET, Some(1));
    let bytes = Aligned([0, 1, 42, 0]);
    let view = AlignedCommand::decode(&bytes.0[..3]).unwrap();
    let PositionedView::Value(args) = view.action();
    assert_eq!(args.value(), 42);
    assert_eq!(
        Positioned::decode(&bytes.0[2..]).unwrap_err(),
        DataLayoutError::InvalidBufferOffset
    );
    let value = AlignedCommand {
        prefix: 0,
        action: Positioned::Value(AtTwo { value: 42 }),
    };
    assert_eq!(value.encode().unwrap(), &bytes.0[..3]);
}
