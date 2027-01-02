//! A failed or pending read is not an empty inventory. Only Ready owns rows.
use super::job::{self, Job};

pub enum SourceList<T> {
    NotRead,
    Loading,
    Ready(Vec<T>),
    Failed(String),
    WorkerStopped,
}

impl<T> SourceList<T> {
    pub fn rows(&self) -> Option<&[T]> {
        match self {
            Self::Ready(rows) => Some(rows),
            _ => None,
        }
    }

    pub fn unavailable_message(&self) -> Option<String> {
        use crate::i18n::tr;
        Some(match self {
            Self::NotRead => tr(
                "Список ещё не загружен.",
                "This list has not been read yet.",
            )
            .into(),
            Self::Loading => tr("Загрузка списка…", "Reading the list…").into(),
            Self::Failed(reason) => crate::trf!(
                "Список недоступен: {}",
                "Could not read the list: {}",
                reason
            ),
            Self::WorkerStopped => tr(
                "Не удалось прочитать список: поток завершился.",
                "The reader stopped before returning a list.",
            )
            .into(),
            Self::Ready(_) => return None,
        })
    }

    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::WorkerStopped)
    }
}

impl<T: Send + 'static> SourceList<T> {
    /// Each reader sends one result. A dropped sender without it is not success.
    pub fn poll(&mut self, slot: &mut Option<Job<Result<Vec<T>, String>>>) {
        let (events, disconnected) = job::drain(slot);
        *self = match events.into_iter().last() {
            Some(Ok(rows)) => Self::Ready(rows),
            Some(Err(reason)) => Self::Failed(reason),
            None if disconnected => Self::WorkerStopped,
            None => return,
        };
        if let Some(mut job) = slot.take() {
            job.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_successful_worker_can_report_even_zero_rows() {
        fn run(result: Option<Result<Vec<u8>, String>>) -> SourceList<u8> {
            let (done, wait) = std::sync::mpsc::channel();
            let mut job = Some(Job::spawn("test-source-in-memory", move |_, tx| {
                if let Some(result) = result {
                    tx.send(result).unwrap();
                }
                drop(tx);
                done.send(()).unwrap();
            }));
            wait.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let mut source = SourceList::Loading;
            source.poll(&mut job);
            assert!(job.is_none());
            source
        }
        assert_eq!(run(Some(Ok(vec![]))).rows(), Some(&[][..]));
        assert_eq!(run(Some(Ok(vec![7]))).rows(), Some(&[7][..]));
        assert!(
            matches!(run(Some(Err("fixture denial".into()))), SourceList::Failed(e) if e=="fixture denial")
        );
        assert!(matches!(run(None), SourceList::WorkerStopped));
    }
}
