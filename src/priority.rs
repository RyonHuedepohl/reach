//! A writer that finishes queued control messages before the next video
//! frame, and keeps only the newest video frame.

use anyhow::{anyhow, Result};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub struct PriorityTx {
    high: mpsc::UnboundedSender<Vec<u8>>,
    video: watch::Sender<Option<Vec<u8>>>,
}

pub struct PriorityRx {
    high: mpsc::UnboundedReceiver<Vec<u8>>,
    video: watch::Receiver<Option<Vec<u8>>>,
}

impl PriorityTx {
    pub fn pair() -> (Self, PriorityRx) {
        let (high_tx, high_rx) = mpsc::unbounded_channel();
        let (video_tx, video_rx) = watch::channel(None);
        (
            Self {
                high: high_tx,
                video: video_tx,
            },
            PriorityRx {
                high: high_rx,
                video: video_rx,
            },
        )
    }

    pub fn send_control(&self, frame: Vec<u8>) -> Result<()> {
        self.high
            .send(frame)
            .map_err(|_| anyhow!("connection closed"))
    }

    pub fn send_video(&self, frame: Vec<u8>) {
        let _ = self.video.send(Some(frame));
    }

    pub fn video_sender(&self) -> watch::Sender<Option<Vec<u8>>> {
        self.video.clone()
    }
}

pub fn spawn_writer<W>(write: W, incoming: PriorityRx) -> JoinHandle<()>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(writer_loop(write, incoming.high, incoming.video))
}

async fn writer_loop<W>(
    mut write: W,
    mut high_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut video_rx: watch::Receiver<Option<Vec<u8>>>,
) where
    W: AsyncWrite + Unpin,
{
    loop {
        while let Ok(frame) = high_rx.try_recv() {
            if write_frame(&mut write, &frame).await.is_err() {
                return;
            }
        }
        tokio::select! {
            biased;
            frame = high_rx.recv() => {
                let Some(frame) = frame else { return };
                if write_frame(&mut write, &frame).await.is_err() {
                    return;
                }
            }
            changed = video_rx.changed() => {
                if changed.is_err() {
                    return;
                }
                while let Ok(frame) = high_rx.try_recv() {
                    if write_frame(&mut write, &frame).await.is_err() {
                        return;
                    }
                }
                let frame = video_rx.borrow_and_update().clone();
                if let Some(frame) = frame {
                    if write_frame(&mut write, &frame).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

async fn write_frame<W>(write: &mut W, frame: &[u8]) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    write.write_all(frame).await?;
    write.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Heartbeat, Message, VideoFrame, CODEC_JPEG};

    #[tokio::test]
    async fn control_is_written_before_the_single_queued_video_frame() {
        let (tx, rx) = PriorityTx::pair();
        for sequence in 1..=5 {
            tx.send_video(
                Message::VideoFrame(VideoFrame {
                    sequence,
                    timestamp_ms: sequence,
                    keyframe: true,
                    codec: CODEC_JPEG,
                    bytes: vec![sequence as u8],
                })
                .to_frame()
                .unwrap(),
            );
        }
        tx.send_control(
            Message::Heartbeat(Heartbeat { timestamp_ms: 1 })
                .to_frame()
                .unwrap(),
        )
        .unwrap();

        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let handle = spawn_writer(client, rx);
        let first = crate::proto::read_message(&mut server).await.unwrap();
        assert!(matches!(first, Message::Heartbeat(_)), "{first:?}");
        let second = crate::proto::read_message(&mut server).await.unwrap();
        match second {
            Message::VideoFrame(frame) => assert_eq!(frame.sequence, 5),
            other => panic!("expected the latest video frame, got {other:?}"),
        }
        drop(tx);
        let _ = handle.await;
    }
}
