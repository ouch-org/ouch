use std::io::{self, BufRead, BufReader, Read};

use lz4_flex::frame::FrameDecoder;

pub struct MultiFrameLz4Decoder<R: Read> {
    decoder: FrameDecoder<BufReader<R>>,
}

impl<R: Read> MultiFrameLz4Decoder<R> {
    pub fn new(reader: R) -> Self {
        Self {
            decoder: FrameDecoder::new(BufReader::new(reader)),
        }
    }
}

impl<R: Read> Read for MultiFrameLz4Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match self.decoder.read(buf)? {
                // 0 at the end of each frame: keep reading frames until the input ends
                0 if !self.decoder.get_mut().fill_buf()?.is_empty() => {}
                bytes => return Ok(bytes),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use lz4_flex::frame::FrameEncoder;

    use super::*;

    fn frame(content: &[u8]) -> Vec<u8> {
        let mut encoder = FrameEncoder::new(Vec::new());
        encoder.write_all(content).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn reads_frames_after_empty_frames() {
        let input = [frame(b"first, "), frame(b""), frame(b""), frame(b"last")].concat();

        let mut output = Vec::new();
        MultiFrameLz4Decoder::new(input.as_slice())
            .read_to_end(&mut output)
            .unwrap();
        assert_eq!(output, b"first, last");
    }

    #[test]
    fn fails_on_a_cut_frame() {
        let input = frame(b"content");
        for len in 1..input.len() {
            let result = MultiFrameLz4Decoder::new(&input[..len]).read_to_end(&mut Vec::new());
            assert!(result.is_err(), "{len}");
        }
    }
}
