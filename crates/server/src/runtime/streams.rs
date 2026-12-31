//! One byte cursor for socket subscriptions, RPC pages and live operators.
use super::ExternalSourceRegistry;
use haltd_contracts::ByteChunk;
use rtt::Rtt;

#[derive(Default, Debug)]
pub(crate) struct ByteCursor {
    pub offset: u64,
    pub generation: Option<u64>,
}

pub(crate) struct ByteStreams<'a>(pub &'a Rtt, pub &'a ExternalSourceRegistry);

impl ByteStreams<'_> {
    pub fn subscribe(&self, id: u32, from_start: bool) -> ByteCursor {
        let (generation, tail) = self
            .1
            .byte_position(id)
            .map_or_else(|| (None, self.0.raw_tail(id)), |(g, t)| (Some(g), t));
        ByteCursor {
            generation,
            offset: if from_start { 0 } else { tail },
        }
    }

    pub fn read(
        &self,
        id: u32,
        cursor: &mut ByteCursor,
        limit: usize,
    ) -> Result<(Vec<ByteChunk>, bool), String> {
        if let Some(page) = self
            .1
            .read_byte_page(id, cursor.offset, cursor.generation, limit)
        {
            let (chunks, next, generation) = page;
            let reset = cursor.generation.is_some_and(|old| old != generation);
            // Keep the reset pending until a frame can carry it.
            if reset && chunks.is_empty() {
                return Ok((chunks, false));
            }
            cursor.generation = Some(generation);
            cursor.offset = next;
            return Ok((chunks, reset));
        }
        if cursor.generation.is_some() {
            return Err("byte source disconnected".into());
        }
        let (chunks, next) = self.0.raw_read_since(id, cursor.offset, limit)?;
        cursor.offset = next;
        Ok((chunks, false))
    }
}
