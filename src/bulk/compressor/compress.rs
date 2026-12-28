use crate::cancel::NeverCancelled;
use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::{FrameCoreInput, FrameSettings, dict_content_size, encode_frame_into_out};
use crate::dict::DictState;
use crate::error::Error;
use crate::workspace::CompressWorkspace;
use std::borrow::Cow;
#[cfg(feature = "parallel")]
use std::sync::Arc;

use super::config::Compressor;

fn encode_frame(
    input: FrameCoreInput<'_, NeverCancelled>,
    workspace: &mut CompressWorkspace,
    blocks: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    encode_frame_into_out(input, workspace, blocks, out)
}

impl<'a> Compressor<'a> {
    fn frame_input(
        &self,
        data: &'a [u8],
        settings: &'a FrameSettings,
    ) -> FrameCoreInput<'a, NeverCancelled> {
        FrameCoreInput {
            data,
            with_checksum: self.toggles.checksum,
            level: self.level,
            window_log: self.window_log,
            settings,
            dict_size: dict_content_size(settings),
            cancel: NeverCancelled,
            sub_chunk_size: None,
            job_last: true,
            job_first: true,
        }
    }

    fn settings_for(
        &self,
        source_len: u64,
        dictionary: Option<DictState<'a>>,
    ) -> FrameSettings<'a> {
        FrameSettings {
            block_size_max: if self.max_block_size == 0 {
                DEFAULT_MAX_BLOCK_SIZE
            } else {
                self.max_block_size as usize
            },
            magicbytes: self.toggles.magicbytes,
            content_size: if self.toggles.include_contentsize {
                Some(self.pledged_src_size.unwrap_or(source_len))
            } else {
                None
            },
            dictionary,
            dict_id: None,
            include_dictid: self.toggles.include_dictid,
            enable_ldm: self.enable_ldm,
            target_cblock_size: self.target_cblock_size,
            strategy: self.strategy,
            hash_log: self.hash_log,
            chain_log: self.chain_log,
            search_log: self.search_log,
            min_match: self.min_match,
            target_length: self.target_length,
            ldm_hash_log: self.ldm_hash_log,
            ldm_bucket_size_log: self.ldm_bucket_size_log,
            ldm_min_match: self.ldm_min_match,
            ldm_hash_rate_log: self.ldm_hash_rate_log,
        }
    }

    fn settings_for_self(&self, source_len: u64) -> FrameSettings<'a> {
        self.settings_for(source_len, self.dictionary.clone())
    }

    fn settings_for_prefix(&self, source_len: u64, prefix: &'a [u8]) -> FrameSettings<'a> {
        self.settings_for(source_len, Some(DictState::Raw(Cow::Borrowed(prefix))))
    }

    /// Compresses a block of data and returns the compressed result.
    ///
    /// The level controls the core encoder's parameters (hash table bits,
    /// minimum match length); a level of `0` also uses zstd's default
    /// (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded.
    pub fn compress(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.check_pledged_size(data.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            return self.mt_compress(data, n_workers.get());
        }
        let settings = self.settings_for_self(data.len() as u64);
        let input = self.frame_input(data, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        Ok(self.out.clone())
    }

    /// Compresses `src` into `dst`, reusing `self.workspace` and `dst.capacity()`.
    ///
    /// `dst` is cleared first; on success its length is the number of
    /// compressed bytes. The same `dst` buffer may be reused across calls.
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded (or the pledged size mismatches).
    pub fn compress_into_vec(&mut self, src: &[u8], dst: &mut Vec<u8>) -> Result<usize, Error> {
        self.check_pledged_size(src.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            let frame = self.mt_compress(src, n_workers.get())?;
            dst.clear();
            dst.extend_from_slice(&frame);
            return Ok(dst.len());
        }
        dst.clear();
        let settings = self.settings_for_self(src.len() as u64);
        let input = self.frame_input(src, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, dst)?;
        Ok(dst.len())
    }

    /// Compresses `src` into the provided slice.
    ///
    /// # Errors
    ///
    /// Returns `Error::DestinationTooSmall` if `dst` is too small, or an error
    /// if the data cannot be encoded.
    pub fn compress_to_slice(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        self.check_pledged_size(src.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            let frame = self.mt_compress(src, n_workers.get())?;
            if dst.len() < frame.len() {
                return Err(Error::DestinationTooSmall);
            }
            dst[..frame.len()].copy_from_slice(&frame);
            return Ok(frame.len());
        }
        let settings = self.settings_for_self(src.len() as u64);
        let input = self.frame_input(src, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        if dst.len() < self.out.len() {
            return Err(Error::DestinationTooSmall);
        }
        dst[..self.out.len()].copy_from_slice(&self.out);
        Ok(self.out.len())
    }

    fn mt_compress(&mut self, data: &[u8], n_workers: u32) -> Result<Vec<u8>, Error> {
        let opts = crate::compress::mt::mt_opts_from_encoder(self)?;
        #[cfg(feature = "parallel")]
        let frame = {
            let cancel = Arc::default();
            crate::compress::mt::mt_encode_with_pool(
                data,
                &opts,
                n_workers,
                None,
                &cancel,
                &self.mt_salt_pool,
                &mut self.workspace,
            )?
        };
        #[cfg(not(feature = "parallel"))]
        let frame = crate::compress::mt::mt_encode_with_pool(
            data,
            &opts,
            n_workers,
            NeverCancelled,
            &self.mt_salt_pool,
            &mut self.workspace,
        )?;
        Ok(frame)
    }

    /// Compresses a single block of data to the given destination buffer.
    ///
    /// Returns the number of bytes written, or an error if the destination
    /// is too small (or the data cannot be encoded).
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or encoding fails.
    pub fn compress_to_buffer<C: crate::write_buf::WriteBuf + ?Sized>(
        &mut self,
        source: &[u8],
        destination: &mut C,
    ) -> Result<usize, Error> {
        self.check_pledged_size(source.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            let frame = self.mt_compress(source, n_workers.get())?;
            destination.write_bytes(0, &frame)?;
            return Ok(frame.len());
        }
        let settings = self.settings_for_self(source.len() as u64);
        let input = self.frame_input(source, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        destination.write_bytes(0, &self.out)?;
        Ok(self.out.len())
    }

    /// Compresses a block of data with `prefix` as its single-use dictionary,
    /// into the given destination buffer.
    ///
    /// The prefix is used as a raw reference window for this call and is not
    /// persisted in the compressor; a prepared dictionary previously set on
    /// the compressor is set aside for this call and used again afterwards.
    /// The prefix is not recorded in the frame (raw-dictionary framing).
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or encoding fails.
    pub fn compress_to_buffer_with_prefix<C: crate::write_buf::WriteBuf + ?Sized>(
        &mut self,
        source: &[u8],
        destination: &mut C,
        prefix: &'a [u8],
    ) -> Result<usize, Error> {
        self.check_pledged_size(source.len() as u64)?;
        let source_len = source.len() as u64;
        let settings = self.settings_for_prefix(source_len, prefix);
        let input = self.frame_input(source, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        destination.write_bytes(0, &self.out)?;
        Ok(self.out.len())
    }

    /// Compresses a block of data with `prefix` as its single-use dictionary,
    /// and returns the compressed result.
    ///
    /// See [`Compressor::compress_to_buffer_with_prefix()`].
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded.
    pub fn compress_with_prefix(
        &mut self,
        data: &[u8],
        prefix: &'a [u8],
    ) -> Result<Vec<u8>, Error> {
        self.check_pledged_size(data.len() as u64)?;
        let data_len = data.len() as u64;
        let settings = self.settings_for_prefix(data_len, prefix);
        let input = self.frame_input(data, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        Ok(self.out.clone())
    }

    /// Errors if a pledged size was set and the actual size differs
    /// (bulk analog of the stream-side size mismatch error).
    const fn check_pledged_size(&self, len: u64) -> Result<(), Error> {
        if let Some(pledged) = self.pledged_src_size
            && pledged != len
        {
            return Err(Error::InvalidArgument(
                "pledged size does not match actual size",
            ));
        }
        Ok(())
    }
}
