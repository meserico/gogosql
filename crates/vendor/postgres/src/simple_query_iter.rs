use crate::connection::ConnectionRef;
use fallible_iterator::FallibleIterator;
use futures_util::StreamExt;
use std::pin::Pin;
use tokio_postgres::{Error, SimpleQueryMessage, SimpleQueryStream};

/// The iterator returned by `simple_query_iter` (GoGoSql patch): the messages of a simple
/// query as they arrive, so a caller can stop reading rows it will not keep.
pub struct SimpleQueryIter<'a> {
    connection: ConnectionRef<'a>,
    it: Pin<Box<SimpleQueryStream>>,
}

impl<'a> SimpleQueryIter<'a> {
    pub(crate) fn new(connection: ConnectionRef<'a>, stream: SimpleQueryStream) -> Self {
        SimpleQueryIter {
            connection,
            it: Box::pin(stream),
        }
    }
}

impl FallibleIterator for SimpleQueryIter<'_> {
    type Item = SimpleQueryMessage;
    type Error = Error;

    fn next(&mut self) -> Result<Option<SimpleQueryMessage>, Error> {
        let it = &mut self.it;
        self.connection
            .block_on(async { it.next().await.transpose() })
    }
}
