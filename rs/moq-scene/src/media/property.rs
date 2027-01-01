use super::*;
use proptest::prelude::*;

proptest! {
	#[test]
	fn sniff_prefix(mut bytes in prop::collection::vec(any::<u8>(),0..=376), size in prop_oneof![Just(0u32), Just(1), 2u32..32, any::<u32>()]) {
		let parse = |mut input: &[u8]| container(&mut input);
		let result = parse(&bytes);
		prop_assert_eq!(result, parse(&bytes[..bytes.len().min(189)]));
		// Exercise truncated and extended MP4 boxes even on short random inputs.
		bytes.splice(..0, size.to_be_bytes().into_iter().chain(*b"ftyp"));
		let result = parse(&bytes);
		if size != 1 && (2..16).contains(&size) {
			prop_assert!(result.is_err());
		}
		bytes.splice(..8, *b"FLV");
		prop_assert_eq!(parse(&bytes), Ok(ContainerFormat::Flv));
	}
}
