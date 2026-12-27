##! Emit the launcher's TLR1 input on the private pipe supplied by the session test.
const KEY = 17
const POINTER = 18
const BUTTON = 19

proc send(tag: Int, payload: Bytes) -> Result[Unit, Error] {
  let source = bytes.pack_le(1, 4)?
  io.write_stdout_bytes(bytes.concat([
    bytes.from_text("TLR1"), bytes.pack_le(tag, 1)?, bytes.pack_le(source.len() + payload.len(), 4)?, source, payload,
  ]))
}

match args {
  ["type-wheel"] => {
    for key in [17, 35, 18, 18, 38] {
      for pressed in [1, 0] {
        send(KEY, bytes.concat([bytes.pack_le(key, 2)?, bytes.pack_le(pressed, 1)?]))?
      }
    }
  }
  ["click-first"] => {
    send(POINTER, bytes.concat([bytes.pack_le(200, 4)?, bytes.pack_le(194, 4)?]))?
    for pressed in [1, 0] {
      send(BUTTON, bytes.from_ints([1, pressed])?)?
    }
  }
  else => {
    eprint "expected type-wheel or click-first"
    exit 2
  }
}
