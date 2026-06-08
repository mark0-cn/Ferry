use crate::crypto::Cipher;
use crate::protocol::Message;
use crate::{Error, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Safety cap on a single frame (64 MiB) to bound allocation.
const MAX_FRAME: u32 = 64 * 1024 * 1024;

/// Encode, encrypt, length-prefix, and write a message.
pub async fn write_message<W>(w: &mut W, cipher: &Cipher, msg: &Message) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let plain = postcard::to_stdvec(msg)?;
    let sealed = cipher.seal(&plain)?;
    let len = sealed.len() as u32;
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&sealed).await?;
    w.flush().await?;
    Ok(())
}

/// Read one length-prefixed frame, decrypt, and decode it.
pub async fn read_message<R>(r: &mut R, cipher: &Cipher) -> Result<Message>
where
    R: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf);
    if len > MAX_FRAME {
        return Err(Error::Protocol(format!("frame too large: {len} bytes")));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf).await?;
    let plain = cipher.open(&buf)?;
    Ok(postcard::from_bytes(&plain)?)
}
