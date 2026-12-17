use proc_macro::TokenStream;
use syn::{parse_macro_input, ItemStruct};

mod common;
mod enum_layout;
mod fixed_offset_layout;
mod variable_offset_layout;

/// Generates an encoder and read-only and mutable views for a struct whose fields
/// start at fixed byte offsets. Its final field can still grow or shrink.
///
/// Usage
/// =====
///
/// ```ignore
///
/// use wheels::Pubkey;
///
/// #[fixed_offset_layout(buffer_offset = 0)]
/// struct FixedTransferArgs {
///     shuttle_id: u32,
///     validator: Option<Pubkey>,
///     #[capacity = 72]
///     encrypted_destination: Vec<u8>,
///     checksum: u16,
/// }
///
/// #[fixed_offset_layout(buffer_offset = 0)]
/// struct TransferWithTrailingPayloadArgs {
///     shuttle_id: u32,
///     #[capacity = 4]
///     reserved_tags: Vec<u8>,
///     #[extendable = 2]
///     payload: Vec<u8>,
/// }
///
/// ```
///
/// The generated code refers directly to `::wheels`, `::alloc`, `::bytemuck`,
/// `::pinocchio`, and `::pinocchio_log`. In `no_std` crates, bring `alloc`
/// into scope with `extern crate alloc;`.
///
/// Layout forms
/// ============
///
/// `fixed_offset_layout` keeps field start offsets stable. It has two encoded
/// size forms:
///
///   - Constant-size layouts.
///
///     All fields have fixed encoded slots. `Vec<T>` fields use
///     `#[capacity = N]`, reserve space for `N` elements, and expose both
///     active `len` and schema `capacity` in generated views. The macro emits
///     `DATA_LEN` and implements `Encodable`, `Decodable`, and
///     `FixedSizeLayout`.
///
///   - Trailing variable-length layouts.
///
///     The final field may use `#[extendable = N]` for a
///     trailing `Vec<T>`, or `#[flexible]` for a trailing `Option<T>`. Earlier
///     fields still have fixed offsets, but total encoded length varies, so the
///     macro emits `MIN_DATA_LEN` and `MAX_DATA_LEN` instead of `DATA_LEN`.
///     These layouts do not implement `FixedSizeLayout`.
///
///     A trailing extendable Vec stores count, capacity, and then all reserved
///     element slots. Canonical `encode()` sets capacity to the element count.
///     Generated getters return `ExtendableVec`, which reads both headers.
///
/// Attributes
/// ==========
///
/// Struct attributes:
///   - `#[fixed_offset_layout(buffer_offset = N)]`, where `N` is `0..=7`
///   - `#[fixed_offset_layout(buffer_offset = any)]`
///
///     - `buffer_offset`
///
///       Mandatory.
///
///       Use `buffer_offset = N` when the input slice always starts at a known
///       offset from an 8-byte aligned base address:
///
///       `(bytes.as_ptr() as usize) % 8`
///
///       Example:
///
///       - if the original account or instruction buffer is 8-byte aligned and
///         the payload slice passed to `decode()` is `&input[1..]`, then
///         `buffer_offset = 1`.
///
///       Fixed offsets are used both at runtime and at compile-time:
///
///       - the generated decoder validates that the actual slice pointer matches
///         this offset
///       - borrowed getters are only generated when their alignment can be
///         guaranteed for every valid encoding under this `buffer_offset`
///
///       Use `buffer_offset = any` when the slice may start at any
///       address. This mode emits no pointer-offset check and rejects borrowed
///       views whose required alignment is greater than 1. Copy-decoded fields
///       such as integer primitives remain supported.
///
/// Field attributes:
///   - `#[capacity = N]`
///
///     - Mandatory for fixed-capacity `Vec<T>` fields.
///     - Reserves space for exactly `N` elements, where `N` must be in `1..=65535`.
///     - The encoded Vec length uses a 1-byte header when `N <= 255`, otherwise
///       a 2-byte header.
///     - Generated views expose an additional `<field>_capacity()` method.
///     - Generated mutable views expose `<field>_mut()` returning
///       `FixedCapacityVec`.
///
///   - `#[extendable = N]`
///
///     - Applicable only to the final field when that field is `Vec<T>`.
///     - `N` must be `1..=8`. The count and capacity each occupy `N` bytes.
///     - For `N = 8`, the supported Vec length is still capped at
///       `u32::MAX`.
///     - An empty vector retains both headers.
///     - Generated immutable getters return `ExtendableVec`.
///     - Generated mutable views expose `<field>_mut()` returning `ExtendableVec`.
///
///   - `#[flexible]`
///
///     - Applicable only to the final field when that field is `Option<T>`.
///     - `None` writes a single zero tag.
///     - `Some(value)` writes a tag byte followed by the value payload.
///
/// Supported field kinds:
///
///   - Plain `bool` and `Option<bool>` are supported.
///     They are encoded as a single backing `u8` byte where `0` means `false`
///     and any non-zero byte decodes as `true`.
///   - `Vec<bool>` and `Option<Vec<T>>` are intentionally not supported.
///   - Plain `Pubkey`/`Address` and `Option<Pubkey>`/`Option<Address>` are
///     supported. Views return borrowed keys.
///   - Integer primitives, fixed-size arrays of integer primitives, and Vecs of
///     supported fixed-value element types are supported.
///   - Vectors of `solana_zero_copy::unaligned::{U16, U32, U64}` can be
///     borrowed at any offset with the `solana-zero-copy` crate's `bytemuck` feature.
///   - `Vec<T>` for user-defined layout element types is supported when `T`
///     implements `FixedSizeLayout`. Child structs must declare `#[fixed_offset_layout]`
///     because each element occupies a fixed-width slot. Fixed-capacity generated views return
///     `FixedLayoutSlice<'_, T>`. Final extendable Vec getters return
///     `ExtendableVec`.
///   - A required child such as `header: Header` must declare `#[fixed_offset_layout]`
///     and have a constant `DATA_LEN`. It occupies exactly its own bytes, in any field
///     position. Read it with `view.header()` and replace it with `view.header_mut().set(&header)?`.
///   - `Option<T>` for a user-defined layout type is supported as the final
///     field. Without `#[flexible]`, `T` must implement `FixedSizeLayout` and
///     a child struct must declare `#[fixed_offset_layout]`. The field reserves a
///     tag and fixed-size payload. With `#[flexible]`,
///     `T` may have a fixed or variable encoded size and must implement
///     `Encodable`, `PrefixDecodable`, and `LayoutBounds`. A child using
///     `option = implicit` requires an exact slice and cannot supply the
///     payload boundary. `None` stores one zero byte and `Some` stores
///     the tag and encoded child.
///
/// APIs
/// ====
///
/// Fields:
///   - `pub const DATA_LEN: usize`
///     for constant-size layouts
///   - `pub const MIN_DATA_LEN: usize` and `pub const MAX_DATA_LEN: usize`
///     for trailing variable-length layouts
///   - `pub const OFFSETS: [usize; N]`
///     for field start offsets
///   - `pub const OFFSET_<FIELD_NAME>: usize` for each field's start offset.
///     For example, `FixedTransferArgs::OFFSET_VALIDATOR` equals `FixedTransferArgs::OFFSETS[1]`.
///     If your struct already defines a constant for that offset under the same name,
///     remove the hand-written definition and use the generated one.
///   - `pub const LEN_WIDTH_<FIELD_NAME>: usize` gives the length header size in bytes for
///     a `Vec<T>`. With `#[capacity = N]` it is 1 byte for `N <= 255` and 2 bytes otherwise.
///     With `#[extendable = N]` it is `N` bytes.
///   - `pub const CAPACITY_WIDTH_<FIELD_NAME>: usize` gives the capacity header size in bytes
///     for a `#[extendable = N]` vector. It is also `N`. Fixed-capacity vectors store only a length header.
///
/// Trait APIs:
///   - all layouts implement `Encodable`
///   - all layouts implement `Decodable` for one complete record, including
///     any reserved vector slots
///   - all layouts implement `PrefixDecodable` to read one record and return
///     its remainder. Constant-size layouts also implement `FixedSizeLayout`
///
/// Methods:
///   - all layouts emit `decode_mut(storage: &impl LayoutStorageMut)`,
///     returning a view that holds the exclusive data borrow
///   - all layouts emit unsafe `decode_unchecked(bytes)` and
///     `decode_mut_unchecked(storage)` fast paths for storage whose complete
///     layout validity is already guaranteed by the caller
///   - layouts ending in an extendable vector also emit `decode_prefix_mut(storage)`
///     to mutate the first record of a shared buffer and preserve subsequent bytes
///   - mutable views expose `<field>_mut()` helpers. A plain POD field returns
///     `&mut T` when its alignment is guaranteed. A copy-decoded integer such
///     as `u32` uses `LayoutCopyMut` with `buffer_offset = any` or when its
///     numeric offset cannot guarantee alignment. Encoded bool/Option fields
///     return slot helpers, required child structs return `FixedLayoutMut`,
///     user-defined nested-layout options return `FixedLayoutOptionMut` or
///     `FlexibleLayoutOptionMut`,
///     fixed-capacity Vec fields return `FixedCapacityVec`, and trailing
///     extendable Vec fields return `ExtendableVec`.
///
/// Import the relevant traits from `wheels::layout` to call `encode`,
/// `encode_to`, `decode`, or `decode_prefix`. These APIs return
/// `DataLayoutError`.
#[proc_macro_attribute]
pub fn fixed_offset_layout(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr_string = attr.to_string();
    let input = parse_macro_input!(item as ItemStruct);

    match fixed_offset_layout::expand_fixed_offset_layout(&attr_string, &input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Generates an encoder and a read-only view for a struct whose field offsets
/// can change with the lengths of earlier options and vectors.
///
/// Usage
/// =====
///
/// ```ignore
///
/// use wheels::Pubkey;
///
/// #[variable_offset_layout(buffer_offset = 1)]
/// struct DepositAndDelegateShuttleWithPrivateTransferArgs {
///     shuttle_id: u32,
///     amount: u64,
///     validator: Option<Pubkey>,
///     #[flexible = 1]
///     encrypted_destination: Vec<u8>,
///     #[flexible = 2]
///     encrypted_data_suffix: Vec<u8>,
/// }
///
/// #[variable_offset_layout(buffer_offset = 1, option = implicit)]
/// struct DepositAndDelegateShuttleArgs {
///     shuttle_id: u32,
///     validator: Option<Pubkey>,
///     amount: u64,
/// }
///
/// ```
///
/// The generated code refers directly to `::wheels`, `::alloc`, `::bytemuck`, and `::pinocchio_log`.
/// In `no_std` crates, bring `alloc` into scope with `extern crate alloc;`.
///
/// Attributes
/// ==========
///
/// Struct attributes:
///   - `#[variable_offset_layout(buffer_offset = N)]`, where `N` is `0..=7`
///   - `#[variable_offset_layout(buffer_offset = any)]`
///   - `#[variable_offset_layout(buffer_offset = N, option = implicit)]`
///
///     - `buffer_offset`
///
///       Mandatory.
///
///       Use `buffer_offset = N` when the input slice always starts at a known
///       offset from an 8-byte aligned base address:
///
///       `(bytes.as_ptr() as usize) % 8`
///
///       Example:
///
///       - if the original instruction input buffer is 8-byte aligned and
///         the payload slice passed to `decode()` is `&input[1..]`, then
///         `buffer_offset = 1`.
///
///       Fixed offsets are used both at runtime and at compile-time:
///
///       - the generated decoder validates that the actual slice pointer matches
///         this offset
///       - borrowed getters are only generated when their alignment can be
///         guaranteed for every valid encoding under this `buffer_offset`
///
///       Use `buffer_offset = any` when the slice may start at any
///       address, such as when decoding the remaining bytes after
///       variable-length data. This mode emits no pointer-offset check and
///       rejects borrowed views whose required alignment is greater than 1.
///       Copy-decoded fields such as integer primitives remain supported.
///
///     - `option = implicit`
///
///       Optional.
///
///       By default, `Option<T>` is encoded explicitly with a tag byte. That
///       default/tagged form is locally self-describing: each option carries
///       its own presence marker, so the meaning of one field does not depend
///       on the total length of the whole struct.
///
///       `option = implicit` instead enables compact `Option<T>` encoding
///       without a tag byte. It is supported only when the struct has no `Vec`
///       fields and the payload sizes of its `Option<T>` fields have unique
///       subset sums.
///
///       In other words, every valid present/absent combination of the
///       implicit options must produce a distinct total encoded length.
///       This makes the implicit form globally length-described: option
///       presence is inferred from the overall encoded length, not from a
///       per-field tag.
///
///       Encoding:
///
///       - `None` omits the optional payload entirely
///       - `Some(value)` writes only the payload bytes
///
///       The generated `decode()` accepts only the total lengths implied by the
///       valid combinations of those implicit options.
///
///       Stability note:
///
///       - Tagged options are easier to extend later because earlier fields
///         remain locally self-describing.
///       - Implicit options are more compact, but future schema evolution can
///         be trickier because adding new trailing options changes the global
///         length mapping used to infer presence.
///       - Adding new trailing fixed-size fields is still possible, but adding
///         more implicit options later may force the layout to stop being
///         representable as `option = implicit`.
///
/// Supported field kinds:
///
///   - Plain `bool` and `Option<bool>` are supported.
///     They are encoded as a single backing `u8` byte where `0` means
///     `false` and any non-zero byte decodes as `true`.
///   - `Vec<bool>` is intentionally not supported by `variable_offset_layout`
///     because its current view API exposes borrowed slices for `Vec` fields.
///   - Required child structs and enums use their own encoding without a field header.
///     Use a self-delimiting child for `header: Header`. A final `#[remainder]` field
///     supplies the child with an exact frame, including for `discriminator = len`.
///     The parent uses the default tagged option encoding.
///   - Plain `Pubkey`/`Address` and `Option<Pubkey>`/`Option<Address>` are supported.
///     `Pubkey` is encoded as 32 raw bytes and views return borrowed keys.
///   - `Vec<Pubkey>`/`Vec<Address>` is supported and views return borrowed key
///     slices.
///   - Vectors of `solana_zero_copy::unaligned::{U16, U32, U64}` can be
///     borrowed at any offset with the `solana-zero-copy` crate's `bytemuck` feature.
///   - A counted `Vec<T>` of user-defined layout elements requires
///     `#[element_size = fixed]` or `#[element_size = variable]`.
///     With `fixed`, `T` must have one known, nonzero encoded width and generated
///     views return `FixedLayoutSlice<'_, T>`. With `variable`, `T` must implement
///     `Encodable`, `PrefixDecodable`, and `LayoutBounds`, and generated views
///     return `VariableLayoutSlice<'_, T>`.
///   - `Option<T>` for a user-defined layout type is supported when `T`
///     has one known encoded width. By default, a tag tells the decoder whether
///     the child follows. Other fields may follow the option because the decoder
///     computes their offsets after reading the tag and any child payload.
///     A final `#[remainder]` option omits the tag. Child layouts are not
///     supported with `option = implicit`.
///
/// Field attributes:
///   - `#[flexible = N]`
///
///     - Required on counted vectors.
///
///     - Examples
///
///       - `#[flexible = 1]`
///       - `#[flexible = 2]`
///       - `#[flexible = 4]`
///       - `#[flexible = 8]`
///
///     The number indicates the width, in bytes, used to encode `Vec` length.
///
///     `N` must be in `1..=8`.
///
///     Length is encoded as an unsigned little-endian integer stored in those
///     `N` bytes. For `N = 8`, the supported Vec length is still capped at
///     `u32::MAX`.
///
///   - `#[remainder]`
///
///     - Use on the final field when the caller supplies the exact instruction bytes.
///       Read the layout with `decode()`. Its boundary comes from the end of the slice.
///     - `Vec<T>` stores consecutive elements. An empty remainder is an empty vector.
///       For a built-in fixed-size type, the payload must contain whole, properly
///       aligned elements so the getter can return a borrowed slice. For example,
///       three remaining bytes cannot encode a `Vec<u16>`.
///     - For a user-defined `T`, write `#[remainder] entries: Vec<T>`. Each child
///       must be self-delimiting (`PrefixDecodable`) and occupy at least one byte.
///       The decoder counts the children in one pass. The getter returns
///       `VariableLayoutSlice<'_, T>`. A known fixed width allows direct indexing.
///       Variable-width children must accept `buffer_offset = any`. A child with a
///       numeric offset requires a compatible first position and a stride divisible by eight.
///     - `Option<T>` stores zero bytes for `None` and exactly one payload for `Some`.
///       Use a built-in fixed-size value or a child with a known, nonzero
///       encoded width. Any other number of remaining bytes is invalid.
///     - For `version: u8` followed by `#[remainder] value: Option<u16>`, `[7]`
///       encodes `None`, `[7, 0, 0]` encodes `Some(0)`, and `[7, 42, 0]` encodes
///       `Some(42)`. Both `[7, 42]` and `[7, 42, 0, 0]` have an invalid length.
///
///   - `#[element_size = fixed | variable]`
///
///     - Required for counted vectors of user-defined layout elements.
///     - Not allowed for supported scalar/POD/key Vec element types like
///       `Vec<u8>` or `Vec<Pubkey>`.
///     - `fixed` means each element has a constant encoded width and the
///       generated getter returns `FixedLayoutSlice<'_, T>`.
///     - `variable` means each element is self-delimiting through prefix
///       decoding and the generated getter returns `VariableLayoutSlice<'_, T>`.
///     - For either form, a numeric `buffer_offset` requires the first row to
///       start at that offset modulo eight. Every possible row width must be
///       divisible by eight so that later rows keep it. For example, 8- and
///       16-byte rows can share a vector. A row declared `any` accepts every start.
///
/// APIs
/// ====
///
/// Fields:
///   - `pub const DATA_LEN: usize`
///     when the layout has exactly one valid encoded length
///   - `pub const DATA_LENS: [usize; N]`
///     when the layout has no `Vec` fields and finitely many exact valid lengths
///   - `pub const DATA_LEN_RANGE: (usize, usize)`
///     when the layout contains a `Vec` field
///
/// Methods:
///   - all layouts implement `Decodable`
///   - tagged/self-delimiting layouts also implement `PrefixDecodable`
///   - `pub fn encode(&self) -> Result<Vec<u8>, DataLayoutError>`
///   - `pub fn encode_to<'a>(&self, out: &'a mut [u8])`
///     `-> Result<&'a mut [u8], DataLayoutError>`
#[proc_macro_attribute]
pub fn variable_offset_layout(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr_string = attr.to_string();
    let input = parse_macro_input!(item as ItemStruct);

    match variable_offset_layout::expand_variable_offset_layout(&attr_string, &input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Declares an enum wire format and generates its encoder and decoder.
///
/// | Declaration | Bytes | How to choose |
/// |---|---|---|
/// | `#[enum_layout(buffer_offset = any)]` or `#[enum_layout(buffer_offset = any, discriminator = tag)]` | `[tag][payload]` | Use for new formats. Variants receive tags in declaration order, starting at `0`. Two variants may wrap the same layout. |
/// | `#[enum_layout(buffer_offset = any, discriminator = len)]` | `[payload]` | Use when the caller supplies an exact frame and each variant has a distinct fixed encoded length. A unit variant occupies zero bytes. |
///
/// An enum with only unit variants decodes to itself. For example, decoding
/// `Switch { On, Off }` returns a `Switch` you can pass directly to your code.
/// Adding the first payload variant changes the decoded type to `SwitchView<'a>`.
/// If the enum is marked `#[non_exhaustive]`, its generated view carries the same
/// attribute, so downstream crates must include a catch-all arm when matching it.
///
/// A variant can wrap one Wheels layout. Matching the generated view gives
/// access to its decoded payload. Generated views derive `Debug`, so a unit-only
/// enum used as a variant payload must implement `Debug` too.
///
/// Named variants must choose exactly one of `#[fixed_offset_layout]` and
/// `#[variable_offset_layout]`. Their fields follow the corresponding struct's
/// encoding rules. The macro derives the payload offset from the enum placement
/// and discriminator. For `Message::Batch { items }` it generates `MessageBatch`
/// and `MessageBatchView<'a>`. Match `MessageView::Batch(args)` to call
/// `args.items()` or borrow the encoded payload with `args.bytes()`.
/// For a variant named `View`, use a unit or tuple variant such as `View(ViewArgs)`.
/// An inline payload would take the decoded enum's `<Enum>View` name.
///
/// A tagged enum can also declare `#[remainder] Data(Vec<u8>)` directly on a
/// variant. Its wire format is `[tag][bytes]`, with no count. Matching
/// `NameView::Data(bytes)` yields an `&[u8]` borrowed from the exact frame.
/// An empty vector occupies just the tag byte.
///
/// A tagged enum can have up to 256 variants. Append new variants to preserve
/// previously assigned tags. Inserting or reordering variants can change their tags.
///
/// A tagged enum implements `PrefixDecodable` when every child can supply its
/// own boundary. A variant wrapping an exact-only layout uses the rest of the
/// enum's exact frame automatically.
///
/// `buffer_offset` is required. It describes the **start of the enum** relative to
/// an eight-byte boundary. The macro checks each payload at compile time.
///
/// | Enum placement | Allowed payload placement |
/// |---|---|
/// | `buffer_offset = any`, either discriminator | `any` |
/// | `buffer_offset = N`, tagged | `any` or `(N + 1) % 8` because the tag occupies one byte |
/// | `buffer_offset = N`, length-discriminated | `any` or `N` because the payload starts at the enum address |
///
/// A numeric `N` must be in `0..=7`. Decoding checks the input address even for a unit variant.
///
/// In a variable-offset struct, a self-delimiting enum field can appear before
/// another field. Use `#[remainder]` on a final enum field that needs exact
/// framing. Direct enum fields in fixed-offset structs are unsupported.
///
/// ```ignore
/// #[enum_layout(buffer_offset = any)]
/// enum Action {
///     Stop,
///     Move(MoveArgs),
/// }
/// let (action, next) = Action::decode_prefix(&[1, 42, 9])?;
/// if let ActionView::Move(args) = action {
///     assert_eq!(args.bytes(), &[42]);
/// }
/// assert_eq!(next, &[9]);
/// ```
#[proc_macro_attribute]
pub fn enum_layout(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as syn::ItemEnum);
    enum_layout::expand(attr.into(), input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}
