##! TLR1 host for software Wayland sessions.

## An output in BGRX scanlines.
export type Screen = {width: Int, height: Int, rows: List[Bytes]}

proc read_bytes(child: ProcessHandle, size: Int) -> Result[Bytes] {
  var left = size
  let parts: List[Bytes] = collect {
    while left > 0 {
      let part = child.read_stdout(if left > 65536 { 65536 } else { left })? ?? b""
      fail "short TLR1 message" if part.is_empty()
      yield part
      left -= part.len()
    }
  }
  Ok(bytes.concat(parts))
}

pure word(data: Bytes, at: Int) -> Result[Int] {
  bytes.unpack_le(data.slice(at, 4), 4)
}

## Apply full, raw damage or tiled damage messages, including their eight-byte serial.
export pure apply(screen: Screen, tag: Int, data: Bytes) -> Result[Screen, Error] {
  let stride = screen.width * 4
  if tag == 2 {
    fail "bad frame size" if data.len() != stride * screen.height + 8
    return Ok(Screen(width: screen.width, height: screen.height, rows: data.slice(8).chunks(stride)))
  }
  fail "expected damage" if tag != 3 and tag != 4
  fail "missing initial frame" if screen.rows.len() != screen.height
  let count = word(data, 8)?
  var at = 12 + 16 * count
  fail "invalid damage table" if count > 64 or at > data.len()
  var rows = screen.rows
  var area = screen.width * screen.height
  for i in range(count) {
    let base = 12 + 16 * i
    let x = word(data, base)?
    let y = word(data, base + 4)?
    let w = word(data, base + 8)?
    let h = word(data, base + 12)?
    fail "invalid rectangle" if w == 0 or h == 0 or x + w > screen.width or y + h > screen.height
    area -= w * h
    fail "excess damage" if area < 0
    let columns = (w + 63) / 64
    let tiles: List[Bytes] = collect {
      if tag == 4 {
        for _ in range(columns * ((h + 63) / 64)) {
          let kind = data.byte_at(at) ?? -1
          fail "invalid tile" if kind != 0 and kind != 1
          at += 1
          let n = kind * 4
          yield data.slice(at, n)
          at += n
        }
      }
    }
    for line in range(h) {
      let row = rows.get(y + line)?
      var parts = [row.slice(0, x * 4)]
      for col in range(columns) {
        let tile = if tag == 4 { tiles.get(line / 64 * columns + col)? } else { b"" }
        let left = w - col * 64
        let pixels = if left > 64 { 64 } else { left }
        if tile.is_empty() {
          parts += [data.slice(at, pixels * 4)]
          at += pixels * 4
        } else {
          parts += [tile.repeat(pixels)?]
        }
      }
      rows[y + line] = bytes.concat(parts.push(row.slice((x + w) * 4)))
    }
  }
  fail "incorrect damage length" if at != data.len()
  Ok(Screen(width: screen.width, height: screen.height, rows:))
}

## Start a bounded, private duplex process. The caller supplies its desktop configuration.
export proc start(command: Command, lifetime: Duration) -> Result[ProcessHandle, Error] {
  Ok(process.spawn_duplex(command, lifetime)?)
}

## Accept the negotiated dimensions before allocating a frame.
export proc ready(child: ProcessHandle) -> Result[Screen, Error] {
  let header = read_bytes(child, 9)?
  fail "expected TLR1 ready" if header != bytes.concat([b"TLR1", bytes.from_ints([1,8,0,0,0])?])
  let size = read_bytes(child, 8)?
  let w = word(size, 0)?
  let h = word(size, 4)?
  fail "invalid screen size" if w < 1 or h < 1 or w > 4096 or h > 4096
  let blank = bytes.from_ints([0])?.repeat(w * 4)?
  let rows: List[Bytes] = collect {
    for _ in range(h) { yield blank }
  }
  Ok(Screen(width: w, height: h, rows:))
}

proc send(child: ProcessHandle, tag: Int, body: Bytes) {
  let message = bytes.concat([b"TLR1", bytes.pack_le(tag, 1)?, bytes.pack_le(body.len(), 4)?, body])
  fail "short TLR1 write" if child.write_stdin(message)? != message.len()
  Ok(())
}

## Wait for one presentation and acknowledge only a reconstructed frame.
export proc next_frame(child: ProcessHandle, screen: Screen) -> Result[Screen, Error] {
  loop {
    let header = read_bytes(child, 9)?
    fail "bad TLR1 header" if !header.starts_with(b"TLR1")
    let tag = header.byte_at(4) ?? 0
    let n = word(header, 5)?
    if tag == 5 {
      fail "bad cursor size" if n < 16 or n > 262160
      let cursor = read_bytes(child, n)?
      let w = word(cursor, 8)?
      let h = word(cursor, 12)?
      fail "bad cursor" if w > 256 or h > 256 or w == 0 != (h == 0) or n != 16 + w * h * 4
      fail "bad empty cursor" if w == 0 and (word(cursor, 0)? != 0 or word(cursor, 4)? != 0)
      continue
    }
    fail "oversized TLR1 message" if n > 1036 + 5 * screen.width * screen.height
    let data = read_bytes(child, n)?
    let updated = apply(screen, tag, data)?
    send(child, 16, data[..8])
    return Ok(updated)
  }
}

## Await a new presentation with the requested BGR pixel under the session deadline.
export proc wait_pixel(child: ProcessHandle, initial: Screen, x: Int, y: Int, bgr: Bytes) -> Result[Screen, Error] {
  fail "invalid pixel condition" if x < 0 or y < 0 or x >= initial.width or y >= initial.height or bgr.len() != 3
  var screen = initial
  loop {
    screen = next_frame(child, screen)?
    return Ok(screen) when screen.rows.get(y)?.slice(x * 4, 3) == bgr
  }
}

## Send an evdev key transition from source one.
export proc key(child: ProcessHandle, code: Int, down: Bool) -> Result[Unit, Error] {
  send(child, 17, bytes.concat([bytes.pack_le(1, 4)?, bytes.pack_le(code, 2)?, bytes.pack_le(if down { 1 } else { 0 }, 1)?]))
}

## Move source one and click the left button.
export proc click(child: ProcessHandle, x: Int, y: Int) -> Result[Unit, Error] {
  let source = bytes.pack_le(1, 4)?
  send(child, 18, bytes.concat([source, bytes.pack_le(x, 4)?, bytes.pack_le(y, 4)?]))
  for down in [1, 0] {
    send(child, 19, bytes.concat([source, bytes.from_ints([1, down])?]))
  }
  Ok(())
}

## Send signed wheel steps from source one.
export proc wheel(child: ProcessHandle, horizontal: Int, vertical: Int) -> Result[Unit, Error] {
  fail "invalid wheel steps" if horizontal < -120 or horizontal > 120 or vertical < -120 or vertical > 120
  send(child, 20, bytes.concat([bytes.pack_le(1, 4)?, bytes.pack_signed(horizontal, 4, "little")?, bytes.pack_signed(vertical, 4, "little")?]))
}

## Keep stdin open until the compositor shuts down after the application's exit.
export proc finish(child: ProcessHandle) -> Result[Unit, Error] {
  loop {
    let log = child.read_stderr(4096)? ?? b""
    break when log.is_empty()
    eprint log.decode_lossy()
  }
  let status = wait child?
  fail "remote compositor failed" if !status.exited_with(0)
  Ok(())
}
