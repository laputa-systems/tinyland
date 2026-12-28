##! Compare raw damage with a partial edge tile beside a solid tile.
use tinyland.xsh.tlr

let serial = bytes.pack_le(42, 8)?
let initial = tlr.Screen(width: 67, height: 3, rows: [])
let blank = b"....".repeat(67)?
let frame = tlr.apply(initial, 2, bytes.concat([serial, blank.repeat(3)?]))?
assert frame.rows == [blank, blank, blank]
let rect = bytes.concat([serial, bytes.pack_le(1, 4)?, bytes.pack_le(1, 4)?, bytes.pack_le(1, 4)?, bytes.pack_le(65, 4)?, bytes.pack_le(2, 4)?])
let fill = b"ABCD".repeat(64)?
let raw = bytes.concat([rect, fill, b"1234", fill, b"5678"])
let tiled = bytes.concat([rect, bytes.pack_le(1, 1)?, b"ABCD", bytes.pack_le(0, 1)?, b"12345678"])
let expected = [blank, bytes.concat([b"....", fill, b"1234...."]), bytes.concat([b"....", fill, b"5678...."])]
assert tlr.apply(frame, 3, raw)?.rows == expected
assert tlr.apply(frame, 4, tiled)?.rows == expected
assert frame.rows == [blank, blank, blank]
assert tlr.apply(frame, 4, tiled.slice(0, tiled.len() - 1)) is Err(_)
assert tlr.apply(frame, 3, bytes.concat([raw, b"!"])) is Err(_)
assert tlr.apply(frame, 4, bytes.concat([rect, b"?"])) is Err(_)
assert tlr.apply(frame, 3, bytes.concat([serial, bytes.pack_le(65, 4)?])) is Err(_)
assert tlr.apply(frame, 2, serial) is Err(_)
assert tlr.apply(frame, 3, bytes.concat([serial, bytes.pack_le(0, 4)?]))? == frame
