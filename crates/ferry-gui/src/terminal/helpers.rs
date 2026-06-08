//! Free helper functions split out of terminal/mod.rs: sixel image decode,
//! stream/OSC parsing, ANSI/selection rendering, port-forward parsing, and small
//! path/util helpers. Grouped here to keep mod.rs focused on TerminalManager.
use super::*;
/// Scan the raw stream for sixel image DCS sequences (`ESC P … q … ST`),
/// accumulating across reads, and decode completed ones into `s.images`.
pub(super) fn scan_sixel(s: &mut Session, bytes: &[u8]) {
    const CAP: usize = 24 * 1024 * 1024; // guard runaway buffers
    for &b in bytes {
        if s.sixel_active {
            if s.sixel_esc {
                s.sixel_esc = false;
                if b == b'\\' {
                    // ST: end of DCS.
                    s.sixel_active = false;
                    let buf = std::mem::take(&mut s.sixel_buf);
                    if let Some((w, h, rgba)) = decode_sixel(&buf) {
                        push_image(s, w, h, rgba);
                    }
                } else {
                    s.sixel_buf.push(0x1b);
                    s.sixel_buf.push(b);
                }
            } else if b == 0x1b {
                s.sixel_esc = true;
            } else if b == 0x9c {
                s.sixel_active = false;
                let buf = std::mem::take(&mut s.sixel_buf);
                if let Some((w, h, rgba)) = decode_sixel(&buf) {
                    push_image(s, w, h, rgba);
                }
            } else {
                s.sixel_buf.push(b);
            }
            if s.sixel_buf.len() > CAP {
                s.sixel_active = false;
                s.sixel_buf.clear();
            }
        } else if s.sixel_esc {
            s.sixel_esc = false;
            if b == b'P' {
                s.sixel_active = true;
                s.sixel_buf.clear();
            }
        } else if b == 0x1b {
            s.sixel_esc = true;
        } else if b == 0x90 {
            s.sixel_active = true;
            s.sixel_buf.clear();
        }
    }
}

/// Append a decoded image to a tab, keeping only the most recent few.
pub(super) fn push_image(s: &mut Session, w: usize, h: usize, rgba: Vec<u8>) {
    s.images.push(DecodedImage { w, h, rgba, tex: None });
    while s.images.len() > 12 {
        s.images.remove(0);
    }
}

pub(super) fn put_sixel(band: &mut Vec<[u8; 4]>, x: usize, v: u8, color: [u8; 3]) {
    let need = (x + 1) * 6;
    if band.len() < need {
        band.resize(need, [0, 0, 0, 0]);
    }
    for row in 0..6 {
        if v & (1 << row) != 0 {
            band[x * 6 + row] = [color[0], color[1], color[2], 255];
        }
    }
}

pub(super) fn hls_to_rgb(h: i64, l: i64, sat: i64) -> [u8; 3] {
    let h = h.rem_euclid(360) as f32;
    let l = (l.clamp(0, 100) as f32) / 100.0;
    let s = (sat.clamp(0, 100) as f32) / 100.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |f: f32| (((f + m) * 255.0) as i32).clamp(0, 255) as u8;
    [to(r), to(g), to(b)]
}

/// Decode a sixel DCS body (everything between `ESC P` and `ST`) to (w, h, RGBA).
pub(super) fn decode_sixel(dcs: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    const MAX_DIM: usize = 4000;
    let qpos = dcs.iter().position(|&b| b == b'q')?;
    let data = &dcs[qpos + 1..];
    let mut pal = vec![[255u8, 255, 255]; 256];
    pal[0] = [0, 0, 0];
    let mut bands: Vec<Vec<[u8; 4]>> = vec![Vec::new()];
    let mut by = 0usize;
    let mut cx = 0usize;
    let mut color = [255u8, 255, 255];
    let n = data.len();
    let mut i = 0usize;
    let read_num = |data: &[u8], i: &mut usize| -> i64 {
        let mut v: i64 = 0;
        let mut any = false;
        while *i < data.len() && data[*i].is_ascii_digit() {
            v = v * 10 + (data[*i] - b'0') as i64;
            *i += 1;
            any = true;
        }
        if any { v } else { -1 }
    };
    while i < n {
        match data[i] {
            b'#' => {
                i += 1;
                let idx = read_num(data, &mut i);
                if idx < 0 {
                    continue;
                }
                let idx = (idx as usize) & 0xff;
                if i < n && data[i] == b';' {
                    i += 1;
                    let space = read_num(data, &mut i);
                    let mut c = [0i64; 3];
                    for slot in c.iter_mut() {
                        if i < n && data[i] == b';' {
                            i += 1;
                            *slot = read_num(data, &mut i);
                        }
                    }
                    pal[idx] = if space == 1 {
                        hls_to_rgb(c[0], c[1], c[2])
                    } else {
                        let cv = |x: i64| ((x.clamp(0, 100) * 255) / 100) as u8;
                        [cv(c[0]), cv(c[1]), cv(c[2])]
                    };
                }
                color = pal[idx];
            }
            b'!' => {
                i += 1;
                let cnt = read_num(data, &mut i).max(1) as usize;
                if i < n && (0x3f..=0x7e).contains(&data[i]) {
                    let v = data[i] - 0x3f;
                    i += 1;
                    if cx + cnt > MAX_DIM {
                        return None;
                    }
                    for _ in 0..cnt {
                        put_sixel(&mut bands[by], cx, v, color);
                        cx += 1;
                    }
                }
            }
            b'$' => {
                cx = 0;
                i += 1;
            }
            b'-' => {
                by += 1;
                cx = 0;
                if bands.len() <= by {
                    bands.push(Vec::new());
                }
                if by * 6 > MAX_DIM {
                    return None;
                }
                i += 1;
            }
            c @ 0x3f..=0x7e => {
                put_sixel(&mut bands[by], cx, c - 0x3f, color);
                cx += 1;
                if cx > MAX_DIM {
                    return None;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    let width = bands.iter().map(|b| b.len() / 6).max().unwrap_or(0);
    let height = bands.len() * 6;
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return None;
    }
    let mut rgba = vec![0u8; width * height * 4];
    for (bi, band) in bands.iter().enumerate() {
        let bw = band.len() / 6;
        for x in 0..bw {
            for row in 0..6 {
                let px = band[x * 6 + row];
                let y = bi * 6 + row;
                let off = (y * width + x) * 4;
                if px[3] != 0 {
                    rgba[off] = px[0];
                    rgba[off + 1] = px[1];
                    rgba[off + 2] = px[2];
                }
                rgba[off + 3] = 255;
            }
        }
    }
    Some((width, height, rgba))
}

/// Encode RGBA pixels as an uncompressed 24-bit BMP (offline-safe, no deps).
pub(super) fn encode_bmp(w: usize, h: usize, rgba: &[u8]) -> Vec<u8> {
    let row_pad = (4 - (w * 3) % 4) % 4;
    let row_size = w * 3 + row_pad;
    let pixels = row_size * h;
    let file_size = 54 + pixels;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixels as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    // BMP rows are bottom-up, BGR.
    for y in (0..h).rev() {
        for x in 0..w {
            let off = (y * w + x) * 4;
            out.push(rgba[off + 2]);
            out.push(rgba[off + 1]);
            out.push(rgba[off]);
        }
        out.extend(std::iter::repeat(0u8).take(row_pad));
    }
    out
}

/// Find http(s):// URLs in the visible screen, as (url, row, start_col, end_col).
/// `row_text` emits exactly one char per column, so char index == column.
pub(super) fn find_urls(screen: &vt100::Screen, rows: u16, cols: u16) -> Vec<(String, u16, u16, u16)> {
    let mut out = Vec::new();
    for row in 0..rows {
        let line = row_text(screen, row, cols);
        let mut i = 0usize; // byte index
        let mut col = 0u16; // column == char index
        let bytes = line.as_bytes();
        while i < line.len() {
            let rest = &line[i..];
            if rest.starts_with("http://") || rest.starts_with("https://") {
                let end_rel = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let mut url = rest[..end_rel].to_string();
                while url.ends_with([
                    '.', ',', ')', ']', '}', '"', '\'', '>', '<', ':', ';', '!', '?',
                ]) {
                    url.pop();
                }
                let span = url.chars().count() as u16;
                if span >= 8 {
                    out.push((url, row, col, col + span));
                }
                // Advance past the matched run.
                let consumed = end_rel.max(1);
                col += rest[..consumed].chars().count() as u16;
                i += consumed;
            } else {
                let ch_len = if bytes[i] < 0x80 {
                    1
                } else {
                    rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1)
                };
                i += ch_len;
                col += 1;
            }
        }
    }
    out
}

/// Cells in the current viewport that fall inside a match of `query`.
pub(super) fn highlight_cells(
    screen: &vt100::Screen,
    query: &str,
    cols: u16,
    rows: u16,
) -> std::collections::HashSet<(u16, u16)> {
    let mut set = std::collections::HashSet::new();
    let q: Vec<char> = query.to_lowercase().chars().collect();
    if q.is_empty() {
        return set;
    }
    for r in 0..rows {
        let mut chars: Vec<(u16, char)> = Vec::with_capacity(cols as usize);
        for col in 0..cols {
            if let Some(cell) = screen.cell(r, col) {
                if cell.is_wide_continuation() {
                    continue;
                }
                let ch = cell.contents().chars().next().unwrap_or(' ');
                chars.push((col, ch.to_lowercase().next().unwrap_or(ch)));
            }
        }
        if chars.len() < q.len() {
            continue;
        }
        for start in 0..=chars.len() - q.len() {
            if (0..q.len()).all(|k| chars[start + k].1 == q[k]) {
                for k in 0..q.len() {
                    set.insert((r, chars[start + k].0));
                }
            }
        }
    }
    set
}

/// Strip ANSI/OSC escape sequences from a string (for trigger matching).
pub(super) fn strip_ansi(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == 0x1b && i + 1 < b.len() {
            match b[i + 1] {
                b'[' => {
                    let mut j = i + 2;
                    while j < b.len() && !(0x40..=0x7e).contains(&b[j]) {
                        j += 1;
                    }
                    i = (j + 1).min(b.len());
                }
                b']' => {
                    let mut j = i + 2;
                    while j < b.len()
                        && b[j] != 0x07
                        && !(b[j] == 0x1b && j + 1 < b.len() && b[j + 1] == b'\\')
                    {
                        j += 1;
                    }
                    i = if j < b.len() && b[j] == 0x07 {
                        j + 1
                    } else {
                        (j + 2).min(b.len())
                    };
                }
                _ => i += 2,
            }
        } else if b[i] == 0x1b {
            i += 1;
        } else {
            let len = utf8_len(b[i]);
            let end = (i + len).min(b.len());
            out.push_str(&s[i..end]);
            i = end;
        }
    }
    out
}

/// Cells to highlight for output triggers, mapped to each rule's color.
pub(super) fn trigger_highlights(
    screen: &vt100::Screen,
    triggers: &[Trigger],
    res: &[Option<regex::Regex>],
    cols: u16,
    rows: u16,
) -> std::collections::HashMap<(u16, u16), Color32> {
    let mut map = std::collections::HashMap::new();
    let active: Vec<(&regex::Regex, Color32)> = triggers
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let color = t.color?;
            if !t.enabled {
                return None;
            }
            let re = res.get(i)?.as_ref()?;
            Some((re, Color32::from_rgb(color[0], color[1], color[2])))
        })
        .collect();
    if active.is_empty() {
        return map;
    }
    for r in 0..rows {
        // Build the row text + a char-index→column map.
        let mut text = String::new();
        let mut col_of: Vec<u16> = Vec::with_capacity(cols as usize);
        for col in 0..cols {
            if let Some(cell) = screen.cell(r, col) {
                if cell.is_wide_continuation() {
                    continue;
                }
                let c = cell.contents();
                let ch = c.chars().next().unwrap_or(' ');
                text.push(ch);
                col_of.push(col);
            }
        }
        for (re, color) in &active {
            for m in re.find_iter(&text) {
                // Map byte range → char indices → columns.
                let start_ci = text[..m.start()].chars().count();
                let end_ci = text[..m.end()].chars().count();
                for ci in start_ci..end_ci {
                    if let Some(&col) = col_of.get(ci) {
                        map.insert((r, col), *color);
                    }
                }
            }
        }
    }
    map
}

/// Walk the raw shell stream, tracking OSC 7 (cwd) and OSC 133 (prompt) marks
/// and capturing per-block command + output text. A trailing partial escape is
/// carried in `osc_buf` for the next chunk.
pub(super) fn scan_stream(s: &mut Session, bytes: &[u8]) {
    let mut data = std::mem::take(&mut s.osc_buf);
    data.extend_from_slice(bytes);
    let n = data.len();
    let mut i = 0;
    while i < n {
        if data[i] == 0x1b {
            if i + 1 >= n {
                s.osc_buf = data[i..].to_vec();
                return;
            }
            match data[i + 1] {
                b']' => match find_osc_terminator(&data[i + 2..]) {
                    Some((content_len, end_off)) => {
                        handle_osc(s, &data[i + 2..i + 2 + content_len]);
                        i += 2 + end_off;
                    }
                    None => {
                        s.osc_buf = data[i..].to_vec();
                        return;
                    }
                },
                b'[' => match find_csi_end(&data[i + 2..]) {
                    Some(end) => {
                        append_raw(s, &data[i..i + 2 + end]); // keep CSI (colors etc.)
                        i += 2 + end;
                    }
                    None => {
                        s.osc_buf = data[i..].to_vec();
                        return;
                    }
                },
                _ => {
                    let end = (i + 2).min(n);
                    append_raw(s, &data[i..end]);
                    i = end;
                }
            }
        } else {
            let start = i;
            while i < n && data[i] != 0x1b {
                i += 1;
            }
            handle_text(s, &data[start..i]);
        }
    }
}

/// Dispatch one OSC body (`<code>;<rest>`): 7 = cwd, 133 = prompt mark.
pub(super) fn handle_osc(s: &mut Session, content: &[u8]) {
    let Some(semi) = content.iter().position(|&c| c == b';') else {
        return;
    };
    let (code, rest) = (&content[..semi], &content[semi + 1..]);
    if code == b"7" {
        if let Some(p) = parse_file_uri(rest) {
            s.shell_cwd = p;
        }
    } else if code == b"133" {
        match rest.first() {
            Some(b'A') => {
                s.cmd_capture = None;
                s.capturing_output = false;
            }
            Some(b'B') => s.cmd_capture = Some(String::new()),
            Some(b'C') => {
                let cmd = clean_command(&s.cmd_capture.take().unwrap_or_default());
                s.blocks.push(Block {
                    command: cmd,
                    output: String::new(),
                    raw: String::new(),
                    exit: None,
                    running: true,
                    collapsed: false,
                    bookmarked: false,
                    started: std::time::Instant::now(),
                    dur_ms: None,
                });
                if s.blocks.len() > 300 {
                    s.blocks.remove(0);
                }
                s.capturing_output = true;
            }
            Some(b'D') => {
                let exit = rest
                    .split(|&c| c == b';')
                    .nth(1)
                    .and_then(|e| std::str::from_utf8(e).ok())
                    .and_then(|e| e.trim().parse::<i32>().ok());
                if let Some(b) = s.blocks.last_mut() {
                    if b.running {
                        b.exit = exit;
                        b.running = false;
                        b.dur_ms = Some(b.started.elapsed().as_millis() as u64);
                    }
                }
                s.capturing_output = false;
            }
            _ => {}
        }
    }
}

/// Literal (non-escape) text between marks goes to the current command or output.
pub(super) fn handle_text(s: &mut Session, text: &[u8]) {
    if let Some(cap) = s.cmd_capture.as_mut() {
        if cap.len() < 4096 {
            cap.push_str(&String::from_utf8_lossy(text));
        }
    } else if s.capturing_output {
        if let Some(b) = s.blocks.last_mut() {
            if b.running {
                let t = String::from_utf8_lossy(text);
                if b.output.len() < 64 * 1024 {
                    b.output.push_str(&t);
                }
                if b.raw.len() < 96 * 1024 {
                    b.raw.push_str(&t);
                }
            }
        }
    }
}

/// Append raw bytes (escape sequences) to the current block's colored buffer.
pub(super) fn append_raw(s: &mut Session, bytes: &[u8]) {
    if s.capturing_output {
        if let Some(b) = s.blocks.last_mut() {
            if b.running && b.raw.len() < 96 * 1024 {
                b.raw.push_str(&String::from_utf8_lossy(bytes));
            }
        }
    }
}

/// Reduce a captured command echo (with backspaces / cursor noise) to one line.
pub(super) fn clean_command(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        match c {
            '\n' | '\r' => break,
            '\u{8}' | '\u{7f}' => {
                out.pop();
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// End offset (just past the final byte) of a CSI sequence body, if complete.
pub(super) fn find_csi_end(s: &[u8]) -> Option<usize> {
    s.iter().position(|&b| (0x40..=0x7e).contains(&b)).map(|p| p + 1)
}

/// Returns (text length, offset just past the terminator): BEL or `ESC \`.
pub(super) fn find_osc_terminator(s: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == 0x07 {
            return Some((i, i + 1));
        }
        if s[i] == 0x1b && i + 1 < s.len() && s[i + 1] == b'\\' {
            return Some((i, i + 2));
        }
        i += 1;
    }
    None
}

pub(super) fn parse_file_uri(text: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(text).ok()?;
    let rest = s.strip_prefix("file://")?;
    let slash = rest.find('/')?; // skip the host component
    Some(percent_decode(&rest[slash..]))
}

pub(super) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Create a fresh session log file under the data dir; returns (file, path).
pub(super) fn open_log(title: &str) -> std::io::Result<(std::fs::File, String)> {
    let dir = ssh::session_log_dir()
        .ok_or_else(|| std::io::Error::other("找不到日志目录"))?;
    std::fs::create_dir_all(&dir)?;
    let safe: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("{safe}-{secs}.log"));
    let file = std::fs::File::create(&path)?;
    Ok((file, path.display().to_string()))
}

/// Parse forward lines into specs (bad lines skipped). Syntax per line:
///   `L 8080:host:80` (or bare `8080:host:80`) · `R 9090:host:3000` · `D 1080`
pub(super) fn parse_forwards(text: &str) -> Vec<ForwardSpec> {
    text.lines().filter_map(parse_forward_line).collect()
}

pub(super) fn parse_forward_line(line: &str) -> Option<ForwardSpec> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    // Optional leading kind token L / R / D; default Local.
    let mut it = t.splitn(2, char::is_whitespace);
    let first = it.next().unwrap_or("");
    let (kind, rest) = match first.to_ascii_uppercase().as_str() {
        "L" => (ForwardKind::Local, it.next().unwrap_or("").trim()),
        "R" => (ForwardKind::Remote, it.next().unwrap_or("").trim()),
        "D" => (ForwardKind::Dynamic, it.next().unwrap_or("").trim()),
        _ => (ForwardKind::Local, t),
    };
    if kind == ForwardKind::Dynamic {
        return Some(ForwardSpec {
            kind,
            local_port: rest.trim().parse().ok()?,
            remote_host: String::new(),
            remote_port: 0,
        });
    }
    let mut parts = rest.split(':');
    let local_port = parts.next()?.trim().parse().ok()?;
    let remote_host = parts.next()?.trim().to_string();
    let remote_port = parts.next()?.trim().parse().ok()?;
    if remote_host.is_empty() {
        return None;
    }
    Some(ForwardSpec {
        kind,
        local_port,
        remote_host,
        remote_port,
    })
}

pub(super) fn forwards_to_text(fs: &[ForwardSpec]) -> String {
    fs.iter()
        .map(|f| match f.kind {
            ForwardKind::Local => format!("L {}:{}:{}", f.local_port, f.remote_host, f.remote_port),
            ForwardKind::Remote => format!("R {}:{}:{}", f.local_port, f.remote_host, f.remote_port),
            ForwardKind::Dynamic => format!("D {}", f.local_port),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Build the jump-host leg of an `SshConfig` from a saved session (None if no jump).
pub(super) fn saved_jump(s: &SavedSession) -> Option<Box<SshConfig>> {
    if s.jump_host.trim().is_empty() {
        return None;
    }
    let auth = match s.jump_auth {
        AuthKind::Password => {
            SshAuth::Password(ssh::decrypt_secret(&s.jump_password_enc).unwrap_or_default())
        }
        AuthKind::Key => SshAuth::Key {
            path: std::path::PathBuf::from(&s.jump_key_path),
            passphrase: ssh::decrypt_secret(&s.jump_passphrase_enc),
        },
    };
    Some(Box::new(SshConfig {
        host: s.jump_host.clone(),
        port: if s.jump_port == 0 { 22 } else { s.jump_port },
        user: s.jump_user.clone(),
        auth,
        jump: None,
        x11: false,
    }))
}

/// One row in the saved-session list: connect / edit / delete buttons.
#[allow(clippy::too_many_arguments)]
pub(super) fn saved_session_row(
    ui: &mut egui::Ui,
    i: usize,
    s: &SavedSession,
    connect: &mut Option<usize>,
    edit: &mut Option<usize>,
    delete: &mut Option<usize>,
    x11_toggle: &mut Option<usize>,
) {
    let kind = if s.auth == AuthKind::Key { "🔑" } else { "🔒" };
    let title = if s.name.trim().is_empty() {
        format!("{}@{}", s.user, s.host)
    } else {
        s.name.clone()
    };
    let detail = format!("{kind} {}@{}:{}", s.user, s.host, s.port);
    ui.horizontal(|ui| {
        // Right-aligned action cluster first, so the connect button fills (and
        // truncates within) the remaining width — lets the left panel shrink.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("🗑").on_hover_text("删除").clicked() {
                *delete = Some(i);
            }
            if ui
                .selectable_label(s.x11, "🖼")
                .on_hover_text(if s.x11 {
                    "X11 转发：已开（点击关闭）"
                } else {
                    "X11 转发：关（点击开启；运行远程图形程序，需本地 X 服务器）"
                })
                .clicked()
            {
                *x11_toggle = Some(i);
            }
            if ui.small_button("✏").on_hover_text("编辑").clicked() {
                *edit = Some(i);
            }
            // Connect button takes the rest of the row and truncates long names.
            let btn = egui::Button::new(format!("🔌 {title}")).truncate();
            if ui
                .add_sized([ui.available_width(), 0.0], btn)
                .on_hover_text(format!("{title}\n{detail}"))
                .clicked()
            {
                *connect = Some(i);
            }
        });
    });
}

pub(super) fn conv(color: vt100::Color, default: Color32, theme: &Theme) -> Color32 {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Idx(i) => palette(i, theme),
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

pub(super) fn palette(i: u8, theme: &Theme) -> Color32 {
    if i < 16 {
        theme.ansi[i as usize]
    } else if i < 232 {
        let n = i - 16;
        let steps = [0u8, 95, 135, 175, 215, 255];
        Color32::from_rgb(
            steps[(n / 36) as usize],
            steps[((n / 6) % 6) as usize],
            steps[(n % 6) as usize],
        )
    } else {
        let v = 8 + (i - 232) * 10;
        Color32::from_rgb(v, v, v)
    }
}

/// Whether cell (row, col) lies within a (possibly reversed) selection.
pub(super) fn in_selection(row: u16, col: u16, sel: ((u16, u16), (u16, u16))) -> bool {
    let (a, b) = sel;
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    (row, col) >= start && (row, col) <= end
}

/// Extract selected text (row-major; trailing spaces trimmed per line).
pub(super) fn extract_selection(screen: &vt100::Screen, sel: ((u16, u16), (u16, u16)), cols: u16) -> String {
    let (a, b) = sel;
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let mut out = String::new();
    for r in start.0..=end.0 {
        let cs = if r == start.0 { start.1 } else { 0 };
        let ce = if r == end.0 { end.1 } else { cols.saturating_sub(1) };
        let mut line = String::new();
        for col in cs..=ce {
            if let Some(cell) = screen.cell(r, col) {
                let cnt = cell.contents();
                line.push_str(if cnt.is_empty() { " " } else { cnt });
            } else {
                line.push(' ');
            }
        }
        out.push_str(line.trim_end());
        if r < end.0 {
            out.push('\n');
        }
    }
    out
}

pub(super) fn key_to_bytes(key: egui::Key, mods: egui::Modifiers) -> Option<Vec<u8>> {
    use egui::Key;
    if mods.ctrl && !mods.alt {
        if let Some(b) = ctrl_byte(key) {
            return Some(vec![b]);
        }
    }
    let seq: &[u8] = match key {
        Key::Enter => b"\r",
        Key::Backspace => b"\x7f",
        Key::Tab => b"\t",
        Key::Escape => b"\x1b",
        Key::ArrowUp => b"\x1b[A",
        Key::ArrowDown => b"\x1b[B",
        Key::ArrowRight => b"\x1b[C",
        Key::ArrowLeft => b"\x1b[D",
        Key::Home => b"\x1b[H",
        Key::End => b"\x1b[F",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        Key::Delete => b"\x1b[3~",
        Key::Insert => b"\x1b[2~",
        _ => return None,
    };
    Some(seq.to_vec())
}

pub(super) fn ctrl_byte(key: egui::Key) -> Option<u8> {
    use egui::Key::*;
    let n: u8 = match key {
        A => 1, B => 2, C => 3, D => 4, E => 5, F => 6, G => 7, H => 8, I => 9,
        J => 10, K => 11, L => 12, M => 13, N => 14, O => 15, P => 16, Q => 17,
        R => 18, S => 19, T => 20, U => 21, V => 22, W => 23, X => 24, Y => 25, Z => 26,
        _ => return None,
    };
    Some(n)
}

// --- SFTP path helpers (remote paths are always '/'-separated) -------------

pub(super) fn file_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string())
}

pub(super) fn join(cwd: &str, name: &str) -> String {
    if cwd.ends_with('/') {
        format!("{cwd}{name}")
    } else {
        format!("{cwd}/{name}")
    }
}

pub(super) fn parent_path(cwd: &str) -> String {
    let t = cwd.trim_end_matches('/');
    match t.rfind('/') {
        None | Some(0) => "/".to_string(),
        Some(idx) => t[..idx].to_string(),
    }
}

pub(super) fn human_size(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

pub(super) fn downloads_dir() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|h| std::path::PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}
