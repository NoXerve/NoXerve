//! NoxDataType payloads (protocol section 5): any bytes a call or reply
//! carries, with a callable table of 0 to 3 entries. Decoding must not
//! panic, and a value that decodes encodes to bytes that decode to it.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_datatype::Payload;

fuzz_target!(|data: &[u8]| {
    let Some((&table, data)) = data.split_first() else {
        return;
    };
    let payload = Payload {
        data: data.to_vec(),
        callables: vec![(); usize::from(table % 4)],
    };
    let Ok(value) = payload.decode() else {
        return;
    };
    let encoded =
        Payload::encode(&value, payload.callables.clone()).expect("a decoded value encodes");
    let again = encoded.decode().expect("an encoded value decodes");
    let twice = Payload::encode(&again, payload.callables).expect("it encodes again");
    assert_eq!(twice.data, encoded.data);
});
