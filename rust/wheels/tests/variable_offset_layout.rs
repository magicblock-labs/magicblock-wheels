extern crate alloc;

use pinocchio::{error::ProgramError, Address};
use wheels::{
    fixed_offset_layout,
    layout::{Decodable, Encodable, LayoutBounds, PrefixDecodable},
    variable_offset_layout, DataLayoutError, Pubkey,
};

#[repr(align(8))]
struct Aligned<const N: usize>([u8; N]);

#[test]
fn layout_vectors_borrow_solana_integers_after_a_one_byte_header() {
    use solana_zero_copy::unaligned::{U16, U32, U64};

    macro_rules! check {
        ($wrapper:ident, $native:ident, $numbers:expr) => {{
            #[fixed_offset_layout(buffer_offset = any)]
            struct Fixed {
                #[capacity = 2]
                amounts: Vec<$wrapper>,
            }
            #[variable_offset_layout(buffer_offset = any)]
            struct Counted {
                #[flexible = 1]
                amounts: Vec<solana_zero_copy::unaligned::$wrapper>,
            }
            #[variable_offset_layout(buffer_offset = any)]
            struct Remainder {
                version: u8,
                #[remainder]
                amounts: Vec<$wrapper>,
            }

            let numbers: [$native; 2] = $numbers;
            let fixed = Fixed {
                amounts: numbers.map($wrapper::from).to_vec(),
            };
            let counted = Counted {
                amounts: fixed.amounts.clone(),
            };
            let encoders: [&dyn Encodable; 2] = [&fixed, &counted];
            for encoder in encoders {
                let mut bytes = Aligned([0; Fixed::DATA_LEN]);
                assert!(encoder.encode_to(&mut bytes.0).unwrap().is_empty());
                assert_eq!(bytes.0[0], 2);
                let payload = &bytes.0[1..];
                assert_eq!(payload, numbers.map($native::to_le_bytes).as_flattened());

                let fixed = Fixed::decode(&bytes.0).unwrap();
                let counted = Counted::decode(&bytes.0).unwrap();
                // The remainder layout treats the count byte as its version.
                let remainder = Remainder::decode(&bytes.0).unwrap();
                for amounts in [fixed.amounts(), counted.amounts(), remainder.amounts()] {
                    let amounts: &[$wrapper] = amounts;
                    assert_eq!(amounts.as_ptr().cast::<u8>(), payload.as_ptr());
                    assert!(amounts.iter().copied().map($native::from).eq(numbers));
                }
            }
        }};
    }

    check!(U16, u16, [0x0102, 0xfedc]);
    check!(U32, u32, [0x0102_0304, 0xfedc_ba98]);
    check!(U64, u64, [0x0102_0304_0506_0708, 0xfedc_ba98_7654_3210]);
}

#[test]
fn required_fixed_child_starts_at_its_declared_offset() {
    #[fixed_offset_layout(buffer_offset = 1)]
    struct Header {
        version: u8,
    }

    #[variable_offset_layout(buffer_offset = 0)]
    struct Record {
        opcode: u8,
        header: Header,
        #[flexible = 2]
        samples: Vec<u16>,
    }

    let record = Record {
        opcode: 7,
        header: Header { version: 3 },
        samples: vec![42],
    };
    let mut bytes = Aligned([0; 6]);
    assert!(record.encode_to(&mut bytes.0).unwrap().is_empty());
    assert_eq!(bytes.0, [7, 3, 1, 0, 42, 0]);
    let view = Record::decode(&bytes.0).unwrap();
    assert_eq!(view.header().version(), 3);
    assert_eq!(view.samples(), &[42]);
}

#[test]
fn required_child_preserves_fixed_width_for_options_and_vectors() {
    #[fixed_offset_layout(buffer_offset = any)]
    struct Header {
        version: u8,
    }

    #[variable_offset_layout(buffer_offset = any)]
    struct Entry {
        header: Header,
    }

    #[variable_offset_layout(buffer_offset = any)]
    struct Batch {
        selected: Option<Entry>,
        #[flexible = 1]
        #[element_size = fixed]
        entries: Vec<Entry>,
    }

    assert_eq!(Entry::FIXED_DATA_LEN, Some(1));
    let batch = Batch::decode(&[1, 7, 2, 11, 19]).unwrap();
    assert_eq!(batch.selected().unwrap().header().version(), 7);
    assert_eq!(batch.entries().len(), 2);
    assert_eq!(batch.entries().get(1).unwrap().header().version(), 19);
}

#[variable_offset_layout(buffer_offset = any)]
struct PubkeyArgs {
    payer: Address,
    validator: Option<Pubkey>,
    amount: u64,
}

#[variable_offset_layout(buffer_offset = any)]
struct RawPubkeyArgs {
    payer: [u8; 32],
    validator: Option<[u8; 32]>,
    amount: u64,
}

#[variable_offset_layout(buffer_offset = any)]
struct CommitFinalizeArgs {
    commit_seq: u32,
    lamports: u64,
    owner: Address,
    allow_undelegation: bool,
    payload_kind: u8,
    #[remainder]
    payload: Vec<u8>,
}

#[test]
fn variable_layout_uses_the_commit_payload_remainder_without_padding_or_header() {
    assert_eq!(CommitFinalizeArgs::DATA_LEN_RANGE, (46, usize::MAX));

    let encoded = CommitFinalizeArgs {
        commit_seq: 7,
        lamports: 11,
        owner: Address::from([9; 32]),
        allow_undelegation: true,
        payload_kind: 1,
        payload: vec![1, 2, 3],
    }
    .encode()
    .unwrap();
    assert_eq!(
        encoded,
        [
            7_u32.to_le_bytes().as_slice(),
            11_u64.to_le_bytes().as_slice(),
            &[9; 32],
            &[1, 1],
            &[1, 2, 3],
        ]
        .concat()
    );

    let view = CommitFinalizeArgs::decode(&encoded).unwrap();
    assert_eq!(view.commit_seq(), 7);
    assert_eq!(view.lamports(), 11);
    assert_eq!(view.owner(), &Address::from([9; 32]));
    assert!(view.allow_undelegation());
    assert_eq!(view.payload_kind(), 1);
    assert_eq!(view.payload(), &[1, 2, 3]);
}

#[test]
fn required_remainder_child_receives_the_exact_frame() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Instruction {
        opcode: u8,
        #[remainder]
        args: CommitFinalizeArgs,
    }

    assert_eq!(Instruction::DATA_LEN_RANGE, (47, usize::MAX));
    let instruction = Instruction {
        opcode: 9,
        args: CommitFinalizeArgs {
            commit_seq: 1,
            lamports: 0,
            owner: Address::from([0; 32]),
            allow_undelegation: true,
            payload_kind: 3,
            payload: vec![8, 9],
        },
    };
    let bytes = instruction.encode().unwrap();
    let view = Instruction::decode(&bytes).unwrap();
    assert_eq!(view.args().bytes(), &bytes[1..]);
    assert_eq!(view.args().payload(), &[8, 9]);
    assert!(Instruction::decode(&bytes[..46]).is_err());
}

#[test]
fn remainder_option_uses_exact_payload_width() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Args {
        version: u8,
        #[remainder]
        value: Option<u16>,
    }

    assert_eq!(Args::DATA_LENS, [1, 3]);
    for (value, expected) in [
        (None, &[7][..]),
        (Some(0), &[7, 0, 0]),
        (Some(42), &[7, 42, 0]),
    ] {
        assert_eq!(Args { version: 7, value }.encode().unwrap(), expected);
        assert_eq!(Args::decode(expected).unwrap().value(), value);
    }
    for bytes in [&[7, 42][..], &[7, 42, 0, 0]] {
        assert_eq!(
            Args::decode(bytes).unwrap_err(),
            DataLayoutError::InvalidDataLength
        );
    }
}

#[test]
fn remainder_option_borrows_after_a_counted_vector() {
    #[variable_offset_layout(buffer_offset = 1)]
    struct Args {
        #[flexible = 1]
        entries: Vec<[u8; 2]>,
        #[remainder]
        samples: Option<[u16; 5]>,
    }

    assert_eq!(Args::DATA_LEN_RANGE, (1, 1 + 255 * 2 + 10));
    let mut storage = Aligned([0; 14]);
    for entries in [vec![], vec![[8, 9]]] {
        for samples in [None, Some([1, 2, 3, 4, 5])] {
            let args = Args {
                entries: entries.clone(),
                samples,
            };
            let len = args.encoded_len().unwrap();
            let bytes = &mut storage.0[1..1 + len];
            assert!(args.encode_to(bytes).unwrap().is_empty());
            let view = Args::decode(bytes).unwrap();
            assert_eq!(view.entries(), entries.as_slice());
            assert_eq!(view.samples(), samples.as_ref());
        }
    }
}

#[test]
fn remainder_option_respects_implicit_option_lengths() {
    #[variable_offset_layout(buffer_offset = 1, option = implicit)]
    struct Args {
        version: u8,
        id: Option<u16>,
        #[remainder]
        samples: Option<[u16; 5]>,
    }

    assert_eq!(Args::DATA_LENS, [1, 3, 11, 13]);
    let mut storage = Aligned([0; 14]);
    for id in [None, Some(42)] {
        for samples in [None, Some([1, 2, 3, 4, 5])] {
            let args = Args {
                version: 7,
                id,
                samples,
            };
            let len = args.encoded_len().unwrap();
            let bytes = &mut storage.0[1..1 + len];
            args.encode_to(bytes).unwrap();
            let view = Args::decode(bytes).unwrap();
            assert_eq!(view.id(), id);
            assert_eq!(view.samples(), samples.as_ref());
        }
    }
}

#[test]
fn remainder_option_validates_a_fixed_size_child_at_the_untagged_offset() {
    #[fixed_offset_layout(buffer_offset = 2)]
    struct Child {
        enabled: Option<bool>,
    }
    #[variable_offset_layout(buffer_offset = 1)]
    struct Args {
        version: u8,
        #[remainder]
        child: Option<Child>,
    }

    assert_eq!(Child::DATA_LEN, 2);
    assert_eq!(Args::DATA_LEN_RANGE, (1, 1 + Child::DATA_LEN));
    let mut storage = Aligned([0; 4]);
    let bytes = &mut storage.0[1..];
    let args = Args {
        version: 7,
        child: Some(Child {
            enabled: Some(true),
        }),
    };
    assert!(args.encode_to(bytes).unwrap().is_empty());
    assert_eq!(bytes, &[7, 1, 1]);
    assert_eq!(
        Args::decode(bytes).unwrap().child().unwrap().enabled(),
        Some(true)
    );
    assert!(Args::decode(&bytes[..1]).unwrap().child().is_none());
    bytes[1] = 2;
    assert_eq!(
        Args::decode(bytes).unwrap_err(),
        DataLayoutError::InvalidOptionTag
    );
}

#[test]
fn remainder_vec_preserves_the_required_offset_of_each_fixed_width_child() {
    #[fixed_offset_layout(buffer_offset = 2)]
    struct Entry {
        value: Option<u8>,
        payload: [u8; 6],
    }

    #[variable_offset_layout(buffer_offset = 1)]
    struct Batch {
        version: u8,
        #[remainder]
        entries: Vec<Entry>,
    }

    assert_eq!(Entry::DATA_LEN, 8);
    assert_eq!(Entry::FIXED_DATA_LEN, Some(8));
    assert_eq!(Batch::DATA_LEN_RANGE, (1, usize::MAX));
    let batch = Batch {
        version: 7,
        entries: vec![
            Entry {
                value: None,
                payload: [0; 6],
            },
            Entry {
                value: Some(42),
                payload: [9; 6],
            },
        ],
    };
    let mut buf = Aligned([0; 18]);
    let bytes = &mut buf.0[1..];
    assert!(batch.encode_to(bytes).unwrap().is_empty());
    assert_eq!(bytes[0], 7);
    let entries = Batch::decode(bytes).unwrap().entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries.get(1).unwrap().value(), Some(42));
    assert!(entries.get(2).is_none());
    assert!(Batch::decode(&bytes[..16]).is_err());

    bytes[9] = 2;
    assert_eq!(
        Batch::decode(bytes).unwrap_err(),
        DataLayoutError::InvalidOptionTag
    );
}

#[test]
fn counted_vectors_preserve_numeric_and_any_row_offsets() {
    #[variable_offset_layout(buffer_offset = 3)]
    struct Row {
        value: u64,
    }

    #[variable_offset_layout(buffer_offset = any)]
    struct Flag {
        value: u8,
    }

    #[variable_offset_layout(buffer_offset = 0)]
    struct Batch {
        version: u8,
        #[flexible = 2]
        #[element_size = fixed]
        rows: Vec<Row>,
        #[flexible = 1]
        #[element_size = fixed]
        flags: Vec<Flag>,
    }

    assert_eq!(Row::DATA_LEN, 8);
    assert_eq!(Flag::DATA_LEN, 1);
    let batch = Batch {
        version: 7,
        rows: vec![Row { value: 11 }, Row { value: 22 }],
        flags: vec![Flag { value: 3 }, Flag { value: 4 }],
    };
    let mut buf = Aligned([0; 22]);
    assert!(batch.encode_to(&mut buf.0).unwrap().is_empty());
    assert_eq!(&buf.0[..3], &[7, 2, 0]);
    assert_eq!(&buf.0[3..11], &11u64.to_le_bytes());
    assert_eq!(&buf.0[11..19], &22u64.to_le_bytes());
    assert_eq!(&buf.0[19..], &[2, 3, 4]);
    let view = Batch::decode(&buf.0).unwrap();
    assert_eq!(view.rows().get(1).unwrap().value(), 22);
    assert_eq!(view.flags().get(1).unwrap().value(), 4);
}

#[test]
fn counted_variable_rows_keep_their_declared_offset_at_both_widths() {
    #[variable_offset_layout(buffer_offset = 1)]
    struct Row {
        key: [u8; 7],
        value: Option<u64>,
    }

    #[variable_offset_layout(buffer_offset = 0)]
    struct Batch {
        #[flexible = 1]
        #[element_size = variable]
        rows: Vec<Row>,
    }

    assert_eq!(Row::DATA_LENS, [8, 16]);
    let values = [None, Some(42), None];
    let batch = Batch {
        rows: values
            .into_iter()
            .map(|value| Row { key: [0; 7], value })
            .collect(),
    };
    let mut bytes = Aligned([0; 33]);
    assert!(batch.encode_to(&mut bytes.0).unwrap().is_empty());
    let rows = Batch::decode(&bytes.0).unwrap().rows();
    assert_eq!(rows.len(), 3);
    for ((row, start), value) in rows.iter().zip([1, 9, 25]).zip(values) {
        assert_eq!(row.bytes().as_ptr(), bytes.0[start..].as_ptr());
        assert_eq!(row.value(), value);
    }
}

#[test]
fn variable_rows_include_spare_capacity_before_the_next_borrowed_field() {
    #[fixed_offset_layout(buffer_offset = 0)]
    struct Row {
        key: [u8; 6],
        #[extendable = 1]
        readings: Vec<u64>,
    }

    #[variable_offset_layout(buffer_offset = 7)]
    struct Batch {
        #[flexible = 1]
        #[element_size = variable]
        rows: Vec<Row>,
        #[remainder]
        totals: Vec<u64>,
    }

    assert_eq!(Row::MIN_DATA_LEN, 8);
    let mut bytes = Aligned([0; 40]);
    bytes.0[7] = 2; // row count
    bytes.0[15] = 1; // first row has room for one reading, currently unused
    bytes.0[24..30].copy_from_slice(&[2; 6]); // second row has no reserved readings
    bytes.0[32..].copy_from_slice(&42u64.to_le_bytes());
    let batch = Batch::decode(&bytes.0[7..]).unwrap();
    let rows = batch.rows();
    assert_eq!(rows.get(0).unwrap().readings().capacity(), 1);
    assert_eq!(rows.get(1).unwrap().key(), [2; 6]);
    assert_eq!(batch.totals(), &[42]);
}

#[test]
fn variable_layout_supports_pubkey_fields() {
    assert_eq!(PubkeyArgs::DATA_LENS, RawPubkeyArgs::DATA_LENS);
    assert_eq!(PubkeyArgs::DATA_LENS, [41, 73]);

    let value = PubkeyArgs {
        payer: Pubkey::from([9; 32]),
        validator: Some(Pubkey::from([1; 32])),
        amount: 200,
    };
    let raw_value = RawPubkeyArgs {
        payer: [9; 32],
        validator: Some([1; 32]),
        amount: 200,
    };

    let encoded = value.encode().unwrap();
    assert_eq!(encoded, raw_value.encode().unwrap());
    assert_eq!(
        encoded,
        [
            [9; 32].as_slice(),
            &[1],
            &[1; 32],
            200_u64.to_le_bytes().as_slice()
        ]
        .concat()
    );

    let view = PubkeyArgs::decode(&encoded).unwrap();
    assert_eq!(view.payer(), &Pubkey::from([9; 32]));
    assert_eq!(view.validator(), Some(&Pubkey::from([1; 32])));
    assert_eq!(view.amount(), 200);
}

#[variable_offset_layout(buffer_offset = any, option = implicit)]
struct ImplicitPubkeyArgs {
    shuttle_id: u32,
    validator: Option<Pubkey>,
    amount: u64,
}

#[test]
fn variable_layout_supports_implicit_pubkey_option() {
    assert_eq!(ImplicitPubkeyArgs::DATA_LENS, [12, 44]);

    let none_value = ImplicitPubkeyArgs {
        shuttle_id: 100,
        validator: None,
        amount: 200,
    };
    assert_eq!(
        none_value.encode().unwrap(),
        [
            100_u32.to_le_bytes().as_slice(),
            200_u64.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let some_value = ImplicitPubkeyArgs {
        shuttle_id: 100,
        validator: Some(Pubkey::from([1; 32])),
        amount: 200,
    };
    let some_encoded = some_value.encode().unwrap();
    assert_eq!(
        some_encoded,
        [
            100_u32.to_le_bytes().as_slice(),
            &[1; 32],
            200_u64.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let view = ImplicitPubkeyArgs::decode(&some_encoded).unwrap();
    assert_eq!(view.shuttle_id(), 100);
    assert_eq!(view.validator(), Some(&Pubkey::from([1; 32])));
    assert_eq!(view.amount(), 200);
}

#[variable_offset_layout(buffer_offset = any)]
struct PubkeyAfterVecArgs {
    header: u16,
    #[flexible = 1]
    payload: Vec<u8>,
    authority: Pubkey,
    checksum: u16,
}

#[test]
fn variable_layout_computes_pubkey_offset_after_variable_field() {
    assert_eq!(PubkeyAfterVecArgs::DATA_LEN_RANGE, (37, 292));

    let value = PubkeyAfterVecArgs {
        header: 7,
        payload: vec![1, 2, 3],
        authority: Pubkey::from([8; 32]),
        checksum: 0xBEEF,
    };
    let encoded = value.encode().unwrap();
    assert_eq!(
        encoded,
        [
            7_u16.to_le_bytes().as_slice(),
            &[3],
            &[1, 2, 3],
            &[8; 32],
            0xBEEF_u16.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let view = PubkeyAfterVecArgs::decode(&encoded).unwrap();
    assert_eq!(view.header(), 7);
    assert_eq!(view.payload(), &[1, 2, 3]);
    assert_eq!(view.authority(), &Pubkey::from([8; 32]));
    assert_eq!(view.checksum(), 0xBEEF);
}

#[variable_offset_layout(buffer_offset = any)]
struct AddressVecArgs {
    header: u16,
    #[flexible = 1]
    signers: Vec<Address>,
    checksum: u16,
}

#[test]
fn variable_layout_supports_address_vec() {
    assert_eq!(AddressVecArgs::DATA_LEN_RANGE, (5, 2 + 1 + 0xFF * 32 + 2));

    let signers = vec![Address::from([1; 32]), Address::from([2; 32])];
    let value = AddressVecArgs {
        header: 7,
        signers: signers.clone(),
        checksum: 0xBEEF,
    };
    let encoded = value.encode().unwrap();
    assert_eq!(
        encoded,
        [
            7_u16.to_le_bytes().as_slice(),
            [2].as_slice(),
            [1; 32].as_slice(),
            [2; 32].as_slice(),
            0xBEEF_u16.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let view = AddressVecArgs::decode(&encoded).unwrap();
    assert_eq!(view.header(), 7);
    assert_eq!(view.signers(), signers.as_slice());
    assert_eq!(view.checksum(), 0xBEEF);
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[fixed_offset_layout(buffer_offset = any)]
struct FixedVerifierEntry {
    verifier_identity: Pubkey,
    verifier_bond: Pubkey,
    weight: u64,
}

#[variable_offset_layout(buffer_offset = any)]
struct NestedFixedOptionArgs {
    header: u8,
    config: Option<FixedVerifierEntry>,
    checksum: u16,
}

#[test]
fn variable_layout_supports_tagged_nested_fixed_option() {
    assert_eq!(NestedFixedOptionArgs::DATA_LEN_RANGE, (4, 76));

    let none = NestedFixedOptionArgs {
        header: 3,
        config: None,
        checksum: 0xBEEF,
    }
    .encode()
    .unwrap();
    assert_eq!(
        none,
        [vec![3, 0], 0xBEEF_u16.to_le_bytes().to_vec()].concat()
    );

    let config = FixedVerifierEntry {
        verifier_identity: Pubkey::from([1; 32]),
        verifier_bond: Pubkey::from([2; 32]),
        weight: 11,
    };
    let some = NestedFixedOptionArgs {
        header: 3,
        config: Some(config.clone()),
        checksum: 0xBEEF,
    }
    .encode()
    .unwrap();
    let mut framed = some.clone();
    framed.extend_from_slice(&[9, 10]);
    let (view, remaining) = NestedFixedOptionArgs::decode_prefix(&framed).unwrap();
    let config_view = view.config().unwrap();

    assert_eq!(view.header(), 3);
    assert_eq!(config_view.verifier_identity(), &config.verifier_identity);
    assert_eq!(config_view.verifier_bond(), &config.verifier_bond);
    assert_eq!(config_view.weight(), config.weight);
    assert_eq!(view.checksum(), 0xBEEF);
    assert_eq!(remaining, &[9, 10]);
}

#[test]
fn variable_layout_rejects_invalid_nested_option_encoding() {
    let mut bytes = NestedFixedOptionArgs {
        header: 3,
        config: None,
        checksum: 0xBEEF,
    }
    .encode()
    .unwrap();
    bytes[1] = 2;

    assert_eq!(
        NestedFixedOptionArgs::decode(&bytes).unwrap_err(),
        DataLayoutError::InvalidOptionTag
    );

    bytes[1] = 1;
    assert_eq!(
        NestedFixedOptionArgs::decode(&bytes).unwrap_err(),
        DataLayoutError::TruncatedPayload
    );
}

#[test]
fn preceding_nested_options_and_vectors_preserve_numeric_child_offset() {
    #[fixed_offset_layout(buffer_offset = any)]
    struct Meta {
        stamp: u64,
    }
    #[fixed_offset_layout(buffer_offset = 4)]
    struct Leaf {
        pad: [u8; 4],
        values: [u64; 2],
    }
    #[variable_offset_layout(buffer_offset = 0)]
    struct Parent {
        meta: Option<Meta>,
        #[flexible = 2]
        #[element_size = fixed]
        entries: Vec<Meta>,
        leaf: Option<Leaf>,
    }

    // The two option tags and two-byte count put the first possible leaf at byte 4.
    for (meta, count, leaf_start) in [
        (None, 0, 4),
        (Some(Meta { stamp: 99 }), 0, 12),
        (None, 2, 20),
        (Some(Meta { stamp: 99 }), 2, 28),
    ] {
        let record = Parent {
            meta,
            entries: (0..count).map(|stamp| Meta { stamp }).collect(),
            leaf: Some(Leaf {
                pad: [0; 4],
                values: [11, 12],
            }),
        };
        let mut storage = Aligned([0; 4 + 3 * Meta::DATA_LEN + Leaf::DATA_LEN]);
        let bytes = &mut storage.0[..leaf_start + Leaf::DATA_LEN];
        assert!(record.encode_to(bytes).unwrap().is_empty());
        let view = Parent::decode(bytes).unwrap();
        let leaf = view.leaf().unwrap();
        assert_eq!(leaf.bytes(), &bytes[leaf_start..]);
        assert_eq!(leaf.values(), &[11, 12]);
    }
}

#[variable_offset_layout(buffer_offset = any)]
struct FixedEntryRegistryArgs {
    registry_revision: u64,
    #[flexible = 4]
    #[element_size = fixed]
    entries: Vec<FixedVerifierEntry>,
}

#[variable_offset_layout(buffer_offset = any)]
struct FixedEntryRegistryWithChecksumArgs {
    registry_revision: u64,
    #[flexible = 1]
    #[element_size = fixed]
    entries: Vec<FixedVerifierEntry>,
    checksum: u16,
}

#[variable_offset_layout(buffer_offset = any)]
struct TinyFixedEntryRegistryArgs {
    registry_revision: u64,
    #[flexible = 1]
    #[element_size = fixed]
    entries: Vec<FixedVerifierEntry>,
}

#[test]
fn variable_layout_supports_fixed_size_layout_vec() {
    assert_eq!(FixedVerifierEntry::DATA_LEN, 72);
    assert_eq!(
        <FixedVerifierEntry as wheels::layout::FixedSizeLayout>::DATA_LEN,
        72
    );
    assert_eq!(
        FixedEntryRegistryArgs::DATA_LEN_RANGE,
        (12, 12 + u32::MAX as usize * 72)
    );

    let identity_a = Pubkey::from([1; 32]);
    let bond_a = Pubkey::from([2; 32]);
    let identity_b = Pubkey::from([3; 32]);
    let bond_b = Pubkey::from([4; 32]);
    let value = FixedEntryRegistryArgs {
        registry_revision: 9,
        entries: vec![
            FixedVerifierEntry {
                verifier_identity: identity_a,
                verifier_bond: bond_a,
                weight: 11,
            },
            FixedVerifierEntry {
                verifier_identity: identity_b,
                verifier_bond: bond_b,
                weight: 13,
            },
        ],
    };

    let encoded = value.encode().unwrap();
    assert_eq!(encoded.len(), 8 + 4 + 2 * FixedVerifierEntry::DATA_LEN);
    assert_eq!(&encoded[..8], 9_u64.to_le_bytes().as_slice());
    assert_eq!(&encoded[8..12], 2_u32.to_le_bytes().as_slice());

    let view = FixedEntryRegistryArgs::decode(&encoded).unwrap();
    assert_eq!(view.registry_revision(), 9);

    let entries = view.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries.as_bytes().len(), 2 * FixedVerifierEntry::DATA_LEN);

    let first = entries.get(0).unwrap();
    assert_eq!(first.verifier_identity(), &identity_a);
    assert_eq!(first.verifier_bond(), &bond_a);
    assert_eq!(first.weight(), 11);

    let weights = entries
        .iter()
        .map(|entry| entry.weight())
        .collect::<Vec<_>>();
    assert_eq!(weights, vec![11, 13]);

    let mut truncated = encoded;
    truncated.pop();
    assert_eq!(
        FixedEntryRegistryArgs::decode(&truncated).unwrap_err(),
        DataLayoutError::TruncatedVectorPayload
    );
}

#[test]
fn variable_layout_computes_offsets_after_fixed_size_layout_vec() {
    assert_eq!(
        FixedEntryRegistryWithChecksumArgs::DATA_LEN_RANGE,
        (11, 11 + 0xFF * FixedVerifierEntry::DATA_LEN)
    );

    let identity = Pubkey::from([5; 32]);
    let bond = Pubkey::from([6; 32]);
    let value = FixedEntryRegistryWithChecksumArgs {
        registry_revision: 12,
        entries: vec![FixedVerifierEntry {
            verifier_identity: identity,
            verifier_bond: bond,
            weight: 17,
        }],
        checksum: 0xBEEF,
    };

    let encoded = value.encode().unwrap();
    let checksum_offset = 8 + 1 + FixedVerifierEntry::DATA_LEN;
    assert_eq!(encoded.len(), checksum_offset + 2);
    assert_eq!(&encoded[..8], 12_u64.to_le_bytes().as_slice());
    assert_eq!(encoded[8], 1);
    assert_eq!(
        &encoded[checksum_offset..checksum_offset + 2],
        0xBEEF_u16.to_le_bytes().as_slice()
    );

    let view = FixedEntryRegistryWithChecksumArgs::decode(&encoded).unwrap();
    assert_eq!(view.registry_revision(), 12);
    assert_eq!(view.checksum(), 0xBEEF);
    let entry = view.entries().get(0).unwrap();
    assert_eq!(entry.verifier_identity(), &identity);
    assert_eq!(entry.verifier_bond(), &bond);
    assert_eq!(entry.weight(), 17);

    let empty = FixedEntryRegistryWithChecksumArgs {
        registry_revision: 13,
        entries: vec![],
        checksum: 0xCAFE,
    };
    let empty_encoded = empty.encode().unwrap();
    assert_eq!(
        empty_encoded,
        [
            13_u64.to_le_bytes().as_slice(),
            &[0],
            0xCAFE_u16.to_le_bytes().as_slice(),
        ]
        .concat()
    );
    let empty_view = FixedEntryRegistryWithChecksumArgs::decode(&empty_encoded).unwrap();
    assert_eq!(empty_view.entries().len(), 0);
    assert_eq!(empty_view.checksum(), 0xCAFE);
}

#[test]
fn variable_layout_rejects_fixed_size_layout_vec_capacity_overflow() {
    let entry = FixedVerifierEntry {
        verifier_identity: Pubkey::from([1; 32]),
        verifier_bond: Pubkey::from([2; 32]),
        weight: 11,
    };
    let value = TinyFixedEntryRegistryArgs {
        registry_revision: 9,
        entries: vec![entry; 256],
    };

    assert_eq!(
        value.encode().unwrap_err(),
        DataLayoutError::LengthExceedsCapacity
    );
}

#[test]
fn nested_counted_vectors_saturate_the_maximum_encoded_length() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Item {
        #[flexible = 4]
        payload: Vec<u8>,
    }

    #[variable_offset_layout(buffer_offset = any)]
    struct Batch {
        #[flexible = 4]
        #[element_size = variable]
        items: Vec<Item>,
    }

    #[fixed_offset_layout(buffer_offset = any)]
    struct Envelope {
        version: u8,
        #[flexible]
        batch: Option<Batch>,
    }

    assert_eq!(
        Item::DATA_LEN_RANGE,
        (4, 4usize.saturating_add(u32::MAX as usize))
    );
    assert_eq!(Batch::DATA_LEN_RANGE, (4, usize::MAX));
    assert_eq!(Envelope::MIN_DATA_LEN, 2);
    assert_eq!(Envelope::MAX_DATA_LEN, usize::MAX);
    assert!(Batch::decode(&[0; 4]).unwrap().items().is_empty());

    let batch = Batch {
        items: vec![Item { payload: vec![42] }],
    };
    let bytes = batch.encode().unwrap();
    assert_eq!(bytes, [1, 0, 0, 0, 1, 0, 0, 0, 42]);
    let items = Batch::decode(&bytes).unwrap().items();
    assert_eq!(items.get(0).unwrap().payload(), &[42]);
}

#[variable_offset_layout(buffer_offset = any)]
struct PrefixEntry {
    id: u16,
    #[flexible = 1]
    payload: Vec<u8>,
}

#[test]
fn flexible_option_in_a_fixed_parent_accepts_a_variable_offset_child() {
    #[fixed_offset_layout(buffer_offset = any)]
    struct Record {
        #[flexible]
        entry: Option<PrefixEntry>,
    }

    let entry = PrefixEntry {
        id: 12,
        payload: vec![5, 6],
    };
    let bytes = Record { entry: Some(entry) }.encode().unwrap();
    assert_eq!(Record::MIN_DATA_LEN, 1);
    assert_eq!(bytes, [1, 12, 0, 2, 5, 6]);
    assert_eq!(
        Record::decode(&bytes).unwrap().entry().unwrap().payload(),
        &[5, 6]
    );
}

#[test]
fn required_child_delimits_itself_before_the_next_field() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Record {
        prefix: Option<u8>,
        entry: PrefixEntry,
        nonce: u8,
    }

    assert_eq!(Record::DATA_LEN_RANGE, (5, 261));
    for (prefix, payload) in [(None, vec![]), (Some(4), vec![5, 6])] {
        let entry = PrefixEntry { id: 12, payload };
        let child_bytes = entry.encode().unwrap();
        let start = if prefix.is_some() { 2 } else { 1 };
        let record = Record {
            prefix,
            entry,
            nonce: 7,
        };
        let mut bytes = record.encode().unwrap();
        assert_eq!(&bytes[start..bytes.len() - 1], child_bytes);
        bytes.push(99);
        let (view, rest) = Record::decode_prefix(&bytes).unwrap();
        assert_eq!(view.entry().bytes().as_ptr(), bytes[start..].as_ptr());
        assert_eq!(view.entry().payload(), record.entry.payload);
        assert_eq!((view.nonce(), rest), (7, &[99][..]));
    }
}

#[test]
fn remainder_vec_reads_self_delimiting_entries_after_an_option() {
    #[variable_offset_layout(buffer_offset = any)]
    struct Log {
        version: Option<u8>,
        #[remainder]
        entries: Vec<PrefixEntry>,
    }

    assert_eq!(PrefixEntry::FIXED_DATA_LEN, None);
    assert_eq!(Log::DATA_LEN_RANGE, (1, usize::MAX));
    let empty = Log {
        version: None,
        entries: vec![],
    }
    .encode()
    .unwrap();
    assert_eq!(empty, [0]);
    assert!(Log::decode(&empty).unwrap().entries().is_empty());

    let log = Log {
        version: Some(7),
        entries: vec![
            PrefixEntry {
                id: 1,
                payload: vec![],
            },
            PrefixEntry {
                id: 2,
                payload: vec![9, 8],
            },
        ],
    };
    let mut buf = [0xff; 11];
    assert_eq!(log.encode_to(&mut buf).unwrap(), &[0xff]);
    let bytes = &buf[..10];
    assert_eq!(bytes, [1, 7, 1, 0, 0, 2, 0, 2, 9, 8]);
    let view = Log::decode(bytes).unwrap();
    let entries = view.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries.as_bytes(), &bytes[2..]);
    assert_eq!(entries.get(1).unwrap().payload(), &[9, 8]);
    assert!(entries.get(2).is_none());
    assert_eq!(entries.iter().map(|e| e.id()).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(
        Log::decode(&bytes[..9]).unwrap_err(),
        DataLayoutError::TruncatedVectorPayload
    );
}

#[variable_offset_layout(buffer_offset = any)]
struct PrefixEntryRegistryArgs {
    version: u8,
    #[flexible = 1]
    #[element_size = variable]
    entries: Vec<PrefixEntry>,
    checksum: u16,
}

#[variable_offset_layout(buffer_offset = any)]
struct PrefixEntryLogArgs {
    #[flexible = 1]
    #[element_size = variable]
    entries: Vec<PrefixEntry>,
}

#[test]
fn variable_layout_supports_prefix_layout_vec() {
    assert_eq!(
        <PrefixEntry as LayoutBounds>::MIN_DATA_LEN,
        PrefixEntry::DATA_LEN_RANGE.0
    );
    assert_eq!(
        <PrefixEntry as LayoutBounds>::MAX_DATA_LEN,
        PrefixEntry::DATA_LEN_RANGE.1
    );
    assert_eq!(PrefixEntry::DATA_LEN_RANGE, (3, 258));
    assert_eq!(PrefixEntryRegistryArgs::DATA_LEN_RANGE, (4, 65794));

    let value = PrefixEntryRegistryArgs {
        version: 7,
        entries: vec![
            PrefixEntry {
                id: 0x1001,
                payload: vec![9, 8],
            },
            PrefixEntry {
                id: 0x1002,
                payload: vec![],
            },
        ],
        checksum: 0xBEEF,
    };

    let encoded = value.encode().unwrap();
    let expected = [
        &[7, 2],
        0x1001_u16.to_le_bytes().as_slice(),
        &[2, 9, 8],
        0x1002_u16.to_le_bytes().as_slice(),
        &[0],
        0xBEEF_u16.to_le_bytes().as_slice(),
    ]
    .concat();
    assert_eq!(encoded, expected);

    let view = PrefixEntryRegistryArgs::decode(&encoded).unwrap();
    assert_eq!(view.version(), 7);
    assert_eq!(view.checksum(), 0xBEEF);

    let entries: wheels::layout::VariableLayoutSlice<'_, PrefixEntry> = view.entries();
    assert_eq!(entries.len(), 2);
    assert!(!entries.is_empty());
    assert_eq!(entries.as_bytes(), &encoded[2..encoded.len() - 2]);

    let first = entries.get(0).unwrap();
    assert_eq!(first.id(), 0x1001);
    assert_eq!(first.payload(), &[9, 8]);

    let second = entries.get(1).unwrap();
    assert_eq!(second.id(), 0x1002);
    assert_eq!(second.payload(), &[]);
    assert!(entries.get(2).is_none());

    let payloads: Vec<_> = entries.iter().map(|entry| entry.payload()).collect();
    assert_eq!(payloads, [[9, 8].as_slice(), &[]]);
}

#[test]
fn variable_layout_rejects_invalid_prefix_layout_vec() {
    let malformed_entry = [0x1001_u16.to_le_bytes().as_slice(), &[2, 9]].concat();
    let encoded = [&[1], malformed_entry.as_slice()].concat();
    assert_eq!(
        PrefixEntryLogArgs::decode(&encoded).unwrap_err(),
        DataLayoutError::TruncatedVectorPayload
    );

    let value = PrefixEntryRegistryArgs {
        version: 7,
        entries: vec![
            PrefixEntry {
                id: 0x1001,
                payload: vec![9, 8],
            },
            PrefixEntry {
                id: 0x1002,
                payload: vec![],
            },
        ],
        checksum: 0xBEEF,
    };
    let mut encoded = value.encode().unwrap();
    encoded[1] = 3;
    assert_eq!(
        PrefixEntryRegistryArgs::decode(&encoded).unwrap_err(),
        DataLayoutError::MissingLengthHeader
    );
}

#[variable_offset_layout(buffer_offset = any)]
struct PrivateTransferArgs {
    shuttle_id: u32,
    amount: u64,
    validator: Option<[u8; 32]>,
    #[flexible = 1]
    encrypted_destination: Vec<u8>,
    #[flexible = 2]
    encrypted_data_suffix: Vec<u8>,
}

#[test]
fn variable_layout_private_args() {
    assert_eq!(
        PrivateTransferArgs::DATA_LEN_RANGE,
        (16, 12 + (1 + 32) + (1 + 0xFF) + (2 + 0xFFFF))
    );

    let value = PrivateTransferArgs {
        shuttle_id: 100,
        amount: 200,
        validator: Some([1; 32]),
        encrypted_destination: vec![1, 2, 3, 4],
        encrypted_data_suffix: vec![10, 20, 30, 40, 50, 60, 70, 80],
    };

    let expected_len = 4 + 8 + (1 + 32) + (1 + 4) + (2 + 8);
    let mut aligned = Aligned([0; 4 + 8 + (1 + 32) + (1 + 4) + (2 + 8)]);

    assert!(aligned.0.len() <= PrivateTransferArgs::DATA_LEN_RANGE.1);
    assert!(aligned.0.len() >= PrivateTransferArgs::DATA_LEN_RANGE.0);

    let bytes = &mut aligned.0;

    // shuttle_id: u32 (offset: 0)
    bytes[0..4].copy_from_slice(&100_u32.to_le_bytes());

    // amount: u64 (offset: 4)
    bytes[4..12].copy_from_slice(&200_u64.to_le_bytes());

    // validator: Option<[u8; 32]> (offset: 12)
    bytes[12] = 1;
    bytes[13..45].copy_from_slice(&[1; 32]);

    // encrypted_destination: Vec<u8> (offset: 45, len_width = 1)
    bytes[45] = 4;
    bytes[46..50].copy_from_slice(&[1, 2, 3, 4]);

    // encrypted_data_suffix: Vec<u8> (offset: 50, len_width = 2)
    bytes[50..52].copy_from_slice(&8_u16.to_le_bytes());
    bytes[52..60].copy_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);

    let view = PrivateTransferArgs::decode(bytes).unwrap();

    assert_eq!(view.shuttle_id(), 100);
    assert_eq!(view.amount(), 200);
    assert_eq!(view.validator(), Some(&[1; 32]));
    assert_eq!(view.encrypted_destination(), &[1, 2, 3, 4]);
    assert_eq!(
        view.encrypted_data_suffix(),
        &[10, 20, 30, 40, 50, 60, 70, 80]
    );

    let encoded = value.encode();
    assert_eq!(encoded, Ok(aligned.0.to_vec()));
    let encoded = encoded.unwrap();

    let mut encoded_out = vec![255; expected_len + 4];
    value.encode_to(&mut encoded_out).unwrap();

    assert_eq!(&encoded_out[..expected_len], &encoded);

    assert_eq!(&encoded_out[expected_len..], &[255, 255, 255, 255]);
}

#[derive(Clone)]
#[variable_offset_layout(buffer_offset = any)]
struct VariableOffsetViewArgs {
    header: u16,
    validator: Option<u32>,
    #[flexible = 1]
    payload: Vec<u8>,
    amount: u64,
    checksum: u16,
}

#[test]
fn variable_layout_computes_offsets_after_variable_fields() {
    assert_eq!(
        VariableOffsetViewArgs::DATA_LEN_RANGE,
        (14, 2 + (1 + 4) + (1 + 0xFF) + 8 + 2)
    );

    let mut aligned = Aligned([0; 21]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&7_u16.to_le_bytes());
    bytes[2] = 1;
    bytes[3..7].copy_from_slice(&9_u32.to_le_bytes());
    bytes[7] = 3;
    bytes[8..11].copy_from_slice(&[1, 2, 3]);
    bytes[11..19].copy_from_slice(&77_u64.to_le_bytes());
    bytes[19..21].copy_from_slice(&0xBEEF_u16.to_le_bytes());

    let view = VariableOffsetViewArgs::decode(bytes).unwrap();

    assert_eq!(view.header(), 7);
    assert_eq!(view.validator(), Some(9));
    assert_eq!(view.payload(), &[1, 2, 3]);
    assert_eq!(view.amount(), 77);
    assert_eq!(view.checksum(), 0xBEEF);
}

#[test]
fn variable_layout_encode_supports_fields_after_variable_fields() {
    let value = VariableOffsetViewArgs {
        header: 7,
        validator: Some(9),
        payload: vec![1, 2, 3],
        amount: 77,
        checksum: 0xBEEF,
    };

    let encoded = value.encode().unwrap();
    assert_eq!(
        encoded,
        [
            7_u16.to_le_bytes().as_slice(),
            &[1],
            9_u32.to_le_bytes().as_slice(),
            &[3],
            &[1, 2, 3],
            77_u64.to_le_bytes().as_slice(),
            0xBEEF_u16.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let mut encoded_out = [255; 24];
    value.encode_to(&mut encoded_out).unwrap();
    assert_eq!(&encoded_out[..encoded.len()], &encoded);
    assert_eq!(&encoded_out[encoded.len()..], &[255, 255, 255]);
}

#[test]
fn variable_layout_encodes_tuple_compositions() {
    let first = BoolArgs {
        enabled: true,
        sponsored: None,
        amount: 9,
    };
    let second = VariableOffsetViewArgs {
        header: 7,
        validator: Some(9),
        payload: vec![1, 2, 3],
        amount: 77,
        checksum: 0xBEEF,
    };
    let third = UnalignedCopyArgs {
        amount: 55,
        counter: 7,
    };

    let first_encoded = first.encode().unwrap();
    let second_encoded = second.encode().unwrap();
    let third_encoded = third.encode().unwrap();

    assert_eq!((first.clone(),).encoded_len().unwrap(), first_encoded.len());

    let two = (first.clone(), second.clone());
    assert_eq!(
        two.encode().unwrap(),
        [first_encoded.as_slice(), second_encoded.as_slice()].concat()
    );

    let three = (first, second, third);
    let expected = [
        first_encoded.as_slice(),
        second_encoded.as_slice(),
        third_encoded.as_slice(),
    ]
    .concat();
    assert_eq!(three.encoded_len().unwrap(), expected.len());
    assert_eq!(three.encode().unwrap(), expected);

    let mut out = vec![255; expected.len() + 2];
    let remaining = three.encode_to(&mut out).unwrap();
    assert_eq!(remaining, &[255, 255]);
    assert_eq!(&out[..expected.len()], &expected);
}

#[test]
fn variable_layout_decode_prefix_returns_remainder_after_vec_layout() {
    let mut aligned = Aligned([0; 23]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&7_u16.to_le_bytes());
    bytes[2] = 1;
    bytes[3..7].copy_from_slice(&9_u32.to_le_bytes());
    bytes[7] = 3;
    bytes[8..11].copy_from_slice(&[1, 2, 3]);
    bytes[11..19].copy_from_slice(&77_u64.to_le_bytes());
    bytes[19..21].copy_from_slice(&0xBEEF_u16.to_le_bytes());
    bytes[21..23].copy_from_slice(&[250, 251]);

    let (view, remaining) = VariableOffsetViewArgs::decode_prefix(bytes).unwrap();

    assert_eq!(view.header(), 7);
    assert_eq!(view.validator(), Some(9));
    assert_eq!(view.payload(), &[1, 2, 3]);
    assert_eq!(view.amount(), 77);
    assert_eq!(view.checksum(), 0xBEEF);
    assert_eq!(view.bytes(), &bytes[..21]);
    assert_eq!(remaining, &[250, 251]);
}

#[test]
fn variable_layout_decode_rejects_trailing_bytes() {
    let mut aligned = Aligned([0; 23]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&7_u16.to_le_bytes());
    bytes[2] = 1;
    bytes[3..7].copy_from_slice(&9_u32.to_le_bytes());
    bytes[7] = 3;
    bytes[8..11].copy_from_slice(&[1, 2, 3]);
    bytes[11..19].copy_from_slice(&77_u64.to_le_bytes());
    bytes[19..21].copy_from_slice(&0xBEEF_u16.to_le_bytes());
    bytes[21..23].copy_from_slice(&[250, 251]);

    let exact_view = VariableOffsetViewArgs::decode(&bytes[..21]).unwrap();
    assert_eq!(exact_view.bytes(), &bytes[..21]);

    assert_eq!(
        VariableOffsetViewArgs::decode(bytes).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
}

#[test]
fn variable_layout_handles_none_and_empty_vec_before_trailing_fields() {
    let mut aligned = Aligned([0; VariableOffsetViewArgs::DATA_LEN_RANGE.0]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&5_u16.to_le_bytes());
    bytes[2] = 0;
    bytes[3] = 0;
    bytes[4..12].copy_from_slice(&55_u64.to_le_bytes());
    bytes[12..14].copy_from_slice(&9_u16.to_le_bytes());

    let view = VariableOffsetViewArgs::decode(bytes).unwrap();

    assert_eq!(view.header(), 5);
    assert_eq!(view.validator(), None);
    assert_eq!(view.payload(), &[]);
    assert_eq!(view.amount(), 55);
    assert_eq!(view.checksum(), 9);
}

#[test]
fn variable_layout_encode_minimal_case_with_trailing_fields() {
    let value = VariableOffsetViewArgs {
        header: 5,
        validator: None,
        payload: vec![],
        amount: 55,
        checksum: 9,
    };

    let encoded = value.encode().unwrap();
    assert_eq!(encoded.len(), VariableOffsetViewArgs::DATA_LEN_RANGE.0);
    assert_eq!(
        encoded,
        [
            5_u16.to_le_bytes().as_slice(),
            &[0],
            &[0],
            55_u64.to_le_bytes().as_slice(),
            9_u16.to_le_bytes().as_slice(),
        ]
        .concat()
    );
}

#[test]
fn variable_layout_encode_to_rejects_small_output_buffer() {
    let value = VariableOffsetViewArgs {
        header: 7,
        validator: Some(9),
        payload: vec![1, 2, 3],
        amount: 77,
        checksum: 0xBEEF,
    };

    let mut out = [0_u8; 20];
    assert_eq!(
        value.encode_to(&mut out).unwrap_err(),
        DataLayoutError::OutputBufferTooSmall
    );
}

#[variable_offset_layout(buffer_offset = 0)]
struct FourByteFlexibleArgs {
    header: u16,
    #[flexible = 4]
    payload: Vec<u16>,
    checksum: u32,
}

#[test]
fn variable_offset_layout_supports_four_byte_length_prefixes() {
    let mut aligned = Aligned([0; 16]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&7_u16.to_le_bytes());
    bytes[2..6].copy_from_slice(&3_u32.to_le_bytes());
    bytes[6..12].copy_from_slice(&[11, 0, 12, 0, 13, 0]);
    bytes[12..16].copy_from_slice(&99_u32.to_le_bytes());

    let view = FourByteFlexibleArgs::decode(bytes).unwrap();
    assert_eq!(view.header(), 7);
    assert_eq!(view.payload(), &[11, 12, 13]);
    assert_eq!(view.checksum(), 99);

    let value = FourByteFlexibleArgs {
        header: 7,
        payload: vec![11, 12, 13],
        checksum: 99,
    };
    assert_eq!(value.encode().unwrap(), bytes.to_vec());
}

#[variable_offset_layout(buffer_offset = any)]
struct EightByteFlexibleArgs {
    tag: u8,
    #[flexible = 8]
    payload: Vec<u8>,
    checksum: u16,
}

#[test]
fn variable_offset_layout_supports_eight_byte_length_prefixes() {
    assert_eq!(EightByteFlexibleArgs::DATA_LEN_RANGE.0, 11);
    assert_eq!(
        EightByteFlexibleArgs::DATA_LEN_RANGE.1,
        11 + u32::MAX as usize
    );

    let mut aligned = Aligned([0; 18]);
    let bytes = &mut aligned.0;

    bytes[0] = 9;
    bytes[1..9].copy_from_slice(&5_u64.to_le_bytes());
    bytes[9..14].copy_from_slice(&[1, 2, 3, 4, 5]);
    bytes[14..16].copy_from_slice(&0xBEEF_u16.to_le_bytes());

    let view = EightByteFlexibleArgs::decode(&bytes[..16]).unwrap();
    assert_eq!(view.tag(), 9);
    assert_eq!(view.payload(), &[1, 2, 3, 4, 5]);
    assert_eq!(view.checksum(), 0xBEEF);

    let value = EightByteFlexibleArgs {
        tag: 9,
        payload: vec![1, 2, 3, 4, 5],
        checksum: 0xBEEF,
    };
    assert_eq!(value.encode().unwrap(), bytes[..16].to_vec());
}

#[test]
fn variable_layout_encode_rejects_vec_len_that_exceeds_len_width() {
    let value = PrivateTransferArgs {
        shuttle_id: 100,
        amount: 200,
        validator: Some([1; 32]),
        encrypted_destination: vec![0; 256],
        encrypted_data_suffix: vec![],
    };

    assert_eq!(
        value.encode().unwrap_err(),
        DataLayoutError::LengthExceedsCapacity
    );
}

#[test]
fn variable_layout_try_view_from_rejects_invalid_option_tag() {
    let mut aligned = Aligned([0; VariableOffsetViewArgs::DATA_LEN_RANGE.0]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&1_u16.to_le_bytes());
    bytes[2] = 2;
    bytes[3] = 0;
    bytes[4..12].copy_from_slice(&11_u64.to_le_bytes());
    bytes[12..14].copy_from_slice(&13_u16.to_le_bytes());

    assert_eq!(
        VariableOffsetViewArgs::decode(bytes).unwrap_err(),
        DataLayoutError::InvalidOptionTag
    );
}

#[test]
fn variable_layout_try_view_from_rejects_truncated_vec_payload() {
    let mut aligned = Aligned([0; VariableOffsetViewArgs::DATA_LEN_RANGE.0]);
    let bytes = &mut aligned.0;

    bytes[0..2].copy_from_slice(&1_u16.to_le_bytes());
    bytes[2] = 0;
    bytes[3] = 11;
    bytes[4..12].copy_from_slice(&11_u64.to_le_bytes());
    bytes[12..14].copy_from_slice(&13_u16.to_le_bytes());

    assert_eq!(
        VariableOffsetViewArgs::decode(bytes).unwrap_err(),
        DataLayoutError::TruncatedVectorPayload
    );
}

#[test]
fn variable_layout_error_converts_to_program_error() {
    let value = VariableOffsetViewArgs {
        header: 7,
        validator: Some(9),
        payload: vec![1, 2, 3],
        amount: 77,
        checksum: 0xBEEF,
    };

    let mut out = [0_u8; 20];
    let err = (|| -> Result<(), ProgramError> {
        value.encode_to(&mut out)?;
        Ok(())
    })()
    .unwrap_err();

    assert_eq!(
        err,
        ProgramError::Custom(DataLayoutError::OutputBufferTooSmall as u32)
    );
    assert_eq!(
        <DataLayoutError as core::convert::TryFrom<ProgramError>>::try_from(err).unwrap(),
        DataLayoutError::OutputBufferTooSmall
    );
}

#[variable_offset_layout(buffer_offset = 0)]
struct BorrowedAfterStableVariableArgs {
    pad: [u8; 7],
    #[flexible = 1]
    prefix: Vec<u64>,
    values: [u64; 2],
}

#[test]
fn variable_layout_allows_borrowed_fields_after_stably_aligned_variable_data() {
    let mut aligned = Aligned([0; 40]);
    let bytes = &mut aligned.0;

    bytes[0..7].copy_from_slice(&[9; 7]);
    bytes[7] = 2;
    bytes[8..24].copy_from_slice(&[10, 0, 0, 0, 0, 0, 0, 0, 11, 0, 0, 0, 0, 0, 0, 0]);
    bytes[24..40].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);

    let view = BorrowedAfterStableVariableArgs::decode(bytes).unwrap();

    assert_eq!(view.pad(), [9; 7]);
    assert_eq!(view.prefix(), &[10, 11]);
    let _: &[u64; 2] = view.values();
    assert_eq!(view.values(), &[1, 2]);
}

#[test]
fn variable_layout_rejects_misaligned_base_buffer_for_borrowed_fields() {
    let mut aligned = Aligned([0; 41]);
    let bytes = &mut aligned.0;

    bytes[1..8].copy_from_slice(&[9; 7]);
    bytes[8] = 2;
    bytes[9..25].copy_from_slice(&[10, 0, 0, 0, 0, 0, 0, 0, 11, 0, 0, 0, 0, 0, 0, 0]);
    bytes[25..41].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);

    assert_eq!(
        BorrowedAfterStableVariableArgs::decode(&bytes[1..]).unwrap_err(),
        DataLayoutError::InvalidBufferOffset
    );
}

#[derive(Clone)]
#[variable_offset_layout(buffer_offset = 1)]
struct UnalignedCopyArgs {
    amount: u64,
    counter: u32,
}

#[test]
fn variable_layout_buffer_offset_one_allows_unaligned_copy_only_views() {
    let mut aligned = Aligned([0; 13]);
    let bytes = &mut aligned.0;
    bytes[1..9].copy_from_slice(&55_u64.to_le_bytes());
    bytes[9..13].copy_from_slice(&7_u32.to_le_bytes());

    let view = UnalignedCopyArgs::decode(&bytes[1..]).unwrap();
    assert_eq!(view.amount(), 55);
    assert_eq!(view.counter(), 7);
}

#[variable_offset_layout(buffer_offset = any)]
struct AnyOffsetArgs {
    amount: u64,
    enabled: bool,
    authority: Pubkey,
    raw: [u8; 32],
    #[flexible = 1]
    payload: Vec<u8>,
    checksum: u16,
}

#[test]
fn variable_layout_any_buffer_offset_decodes_copy_and_alignment_one_views() {
    let mut aligned = Aligned([0; 80]);
    let bytes = &mut aligned.0[1..];

    bytes[0..8].copy_from_slice(&55_u64.to_le_bytes());
    bytes[8] = 1;
    bytes[9..41].copy_from_slice(&[2; 32]);
    bytes[41..73].copy_from_slice(&[3; 32]);
    bytes[73] = 3;
    bytes[74..77].copy_from_slice(&[4, 5, 6]);
    bytes[77..79].copy_from_slice(&9_u16.to_le_bytes());

    let view = AnyOffsetArgs::decode(&bytes[..79]).unwrap();

    assert_eq!(view.amount(), 55);
    assert!(view.enabled());
    assert_eq!(view.authority(), &Pubkey::from([2; 32]));
    assert_eq!(view.raw(), &[3; 32]);
    assert_eq!(view.payload(), &[4, 5, 6]);
    assert_eq!(view.checksum(), 9);
}

#[derive(Clone)]
#[variable_offset_layout(buffer_offset = any)]
struct BoolArgs {
    enabled: bool,
    sponsored: Option<bool>,
    amount: u16,
}

#[test]
fn variable_layout_supports_bool_and_tagged_option_bool() {
    assert_eq!(BoolArgs::DATA_LENS, [4, 5]);

    let none_bytes = [2, 0, 9, 0].to_vec();
    let none_view = BoolArgs::decode(&none_bytes).unwrap();
    assert!(none_view.enabled());
    assert_eq!(none_view.sponsored(), None);
    assert_eq!(none_view.amount(), 9);

    let some_bytes = [7, 1, 3, 9, 0].to_vec();
    let some_view = BoolArgs::decode(&some_bytes).unwrap();
    assert!(some_view.enabled());
    assert_eq!(some_view.sponsored(), Some(true));
    assert_eq!(some_view.amount(), 9);

    let value = BoolArgs {
        enabled: true,
        sponsored: Some(true),
        amount: 9,
    };
    assert_eq!(value.encode().unwrap(), vec![1, 1, 1, 9, 0]);
}

#[test]
fn variable_layout_decode_prefix_returns_remainder_after_tagged_option_layout() {
    let mut aligned = Aligned([0; 6]);
    let bytes = &mut aligned.0;

    bytes[0] = 2;
    bytes[1] = 0;
    bytes[2..4].copy_from_slice(&9_u16.to_le_bytes());
    bytes[4..6].copy_from_slice(&[250, 251]);

    let (view, remaining) = BoolArgs::decode_prefix(bytes).unwrap();

    assert!(view.enabled());
    assert_eq!(view.sponsored(), None);
    assert_eq!(view.amount(), 9);
    assert_eq!(view.bytes(), &bytes[..4]);
    assert_eq!(remaining, &[250, 251]);
}

#[test]
fn variable_layout_decodes_implicit_option_value_exactly() {
    let none = <Option<BoolArgs> as Decodable>::decode(&[]).unwrap();
    assert!(none.is_none());

    let mut some_aligned = Aligned([0; 5]);
    let some_bytes = &mut some_aligned.0;
    some_bytes.copy_from_slice(&[7, 1, 3, 9, 0]);
    let some = <Option<BoolArgs> as Decodable>::decode(some_bytes)
        .unwrap()
        .unwrap();
    assert!(some.enabled());
    assert_eq!(some.sponsored(), Some(true));
    assert_eq!(some.amount(), 9);

    let mut trailing_aligned = Aligned([0; 6]);
    let trailing_bytes = &mut trailing_aligned.0;
    trailing_bytes.copy_from_slice(&[7, 1, 3, 9, 0, 250]);
    assert_eq!(
        <Option<BoolArgs> as Decodable>::decode(trailing_bytes).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
}

#[variable_offset_layout(buffer_offset = any, option = implicit)]
struct ImplicitOptionArgs {
    shuttle_id: u32,
    validator: Option<[u8; 32]>,
    amount: u64,
}

#[test]
fn variable_layout_supports_implicit_option_without_tag() {
    assert_eq!(ImplicitOptionArgs::DATA_LENS, [12, 44]);

    let none_value = ImplicitOptionArgs {
        shuttle_id: 100,
        amount: 200,
        validator: None,
    };
    let some_value = ImplicitOptionArgs {
        shuttle_id: 100,
        amount: 200,
        validator: Some([1; 32]),
    };

    let none_encoded = none_value.encode().unwrap();
    assert_eq!(none_encoded.len(), 12);
    assert_eq!(
        none_encoded,
        [
            100_u32.to_le_bytes().as_slice(),
            200_u64.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let some_encoded = some_value.encode().unwrap();
    assert_eq!(some_encoded.len(), 44);
    assert_eq!(
        some_encoded,
        [
            100_u32.to_le_bytes().as_slice(),
            &[1; 32],
            200_u64.to_le_bytes().as_slice(),
        ]
        .concat()
    );

    let none_view = ImplicitOptionArgs::decode(&none_encoded).unwrap();
    assert_eq!(none_view.shuttle_id(), 100);
    assert_eq!(none_view.amount(), 200);
    assert_eq!(none_view.validator(), None);

    let some_view = ImplicitOptionArgs::decode(&some_encoded).unwrap();
    assert_eq!(some_view.shuttle_id(), 100);
    assert_eq!(some_view.amount(), 200);
    assert_eq!(some_view.validator(), Some(&[1; 32]));
}

#[variable_offset_layout(buffer_offset = any, option = implicit)]
struct ImplicitOptionWithTrailingArgs {
    header: u16,
    validator: Option<[u8; 4]>,
    amount: u64,
    checksum: u16,
}

#[test]
fn variable_layout_computes_offsets_after_implicit_option() {
    assert_eq!(ImplicitOptionWithTrailingArgs::DATA_LENS, [12, 16]);

    let none_bytes = [
        7_u16.to_le_bytes().as_slice(),
        55_u64.to_le_bytes().as_slice(),
        0xBEEF_u16.to_le_bytes().as_slice(),
    ]
    .concat();
    let none_view = ImplicitOptionWithTrailingArgs::decode(&none_bytes).unwrap();
    assert_eq!(none_view.header(), 7);
    assert_eq!(none_view.validator(), None);
    assert_eq!(none_view.amount(), 55);
    assert_eq!(none_view.checksum(), 0xBEEF);

    let some_bytes = [
        7_u16.to_le_bytes().as_slice(),
        &[9, 8, 7, 6],
        55_u64.to_le_bytes().as_slice(),
        0xBEEF_u16.to_le_bytes().as_slice(),
    ]
    .concat();
    let some_view = ImplicitOptionWithTrailingArgs::decode(&some_bytes).unwrap();
    assert_eq!(some_view.header(), 7);
    assert_eq!(some_view.validator(), Some([9, 8, 7, 6]));
    assert_eq!(some_view.amount(), 55);
    assert_eq!(some_view.checksum(), 0xBEEF);
}

#[test]
fn variable_layout_rejects_invalid_implicit_option_length() {
    let bytes = [
        7_u16.to_le_bytes().as_slice(),
        &[1, 2, 3, 4],
        55_u64.to_le_bytes().as_slice(),
    ]
    .concat();

    assert_eq!(
        ImplicitOptionWithTrailingArgs::decode(&bytes).unwrap_err(),
        DataLayoutError::InvalidDataLength
    );
}

#[variable_offset_layout(buffer_offset = any, option = implicit)]
struct MultiImplicitOptionArgs {
    amount: u64,
    split: u32,
    flags: Option<u8>,
    client_ref_id: Option<u64>,
}

#[test]
fn variable_layout_supports_multiple_implicit_options_with_unique_subset_sums() {
    assert_eq!(MultiImplicitOptionArgs::DATA_LENS, [12, 13, 20, 21]);

    let none = MultiImplicitOptionArgs {
        amount: 11,
        split: 2,
        flags: None,
        client_ref_id: None,
    };
    let flags_only = MultiImplicitOptionArgs {
        amount: 11,
        split: 2,
        flags: Some(7),
        client_ref_id: None,
    };
    let client_ref_id_only = MultiImplicitOptionArgs {
        amount: 11,
        split: 2,
        flags: None,
        client_ref_id: Some(99),
    };
    let both = MultiImplicitOptionArgs {
        amount: 11,
        split: 2,
        flags: Some(7),
        client_ref_id: Some(99),
    };

    assert_eq!(none.encode().unwrap().len(), 12);
    assert_eq!(flags_only.encode().unwrap().len(), 13);
    assert_eq!(client_ref_id_only.encode().unwrap().len(), 20);
    assert_eq!(both.encode().unwrap().len(), 21);

    let none_encoded = none.encode().unwrap();
    let none_view = MultiImplicitOptionArgs::decode(&none_encoded).unwrap();
    assert_eq!(none_view.amount(), 11);
    assert_eq!(none_view.split(), 2);
    assert_eq!(none_view.flags(), None);
    assert_eq!(none_view.client_ref_id(), None);

    let flags_only_encoded = flags_only.encode().unwrap();
    let flags_only_view = MultiImplicitOptionArgs::decode(&flags_only_encoded).unwrap();
    assert_eq!(flags_only_view.flags(), Some(7));
    assert_eq!(flags_only_view.client_ref_id(), None);

    let client_ref_id_only_encoded = client_ref_id_only.encode().unwrap();
    let client_ref_id_only_view =
        MultiImplicitOptionArgs::decode(&client_ref_id_only_encoded).unwrap();
    assert_eq!(client_ref_id_only_view.flags(), None);
    assert_eq!(client_ref_id_only_view.client_ref_id(), Some(99));

    let both_encoded = both.encode().unwrap();
    let both_view = MultiImplicitOptionArgs::decode(&both_encoded).unwrap();
    assert_eq!(both_view.flags(), Some(7));
    assert_eq!(both_view.client_ref_id(), Some(99));
}

#[variable_offset_layout(buffer_offset = any, option = implicit)]
struct ImplicitBoolArgs {
    amount: u16,
    gasless: Option<bool>,
    split: u8,
}

#[test]
fn variable_layout_supports_implicit_option_bool() {
    assert_eq!(ImplicitBoolArgs::DATA_LENS, [3, 4]);

    let none_value = ImplicitBoolArgs {
        amount: 11,
        gasless: None,
        split: 2,
    };
    let some_value = ImplicitBoolArgs {
        amount: 11,
        gasless: Some(true),
        split: 2,
    };

    assert_eq!(none_value.encode().unwrap(), vec![11, 0, 2]);
    assert_eq!(some_value.encode().unwrap(), vec![11, 0, 1, 2]);

    let some_nonzero_bytes = vec![11, 0, 9, 2];
    let some_view = ImplicitBoolArgs::decode(&some_nonzero_bytes).unwrap();
    assert_eq!(some_view.amount(), 11);
    assert_eq!(some_view.gasless(), Some(true));
    assert_eq!(some_view.split(), 2);
}
