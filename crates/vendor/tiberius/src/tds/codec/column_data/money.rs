use crate::{error::Error, numeric::Numeric, sql_read_bytes::SqlReadBytes, ColumnData};

/// GoGoSql patch: money is a 64-bit (smallmoney a 32-bit) integer scaled by 10 000. Upstream
/// divides it into an `f64`, which loses digits above 2^53 units; it is returned here as an
/// exact `Numeric` with scale 4 instead. NULL stays `F64(None)`, as the column metadata gives it.
pub(crate) async fn decode<R>(src: &mut R, len: u8) -> crate::Result<ColumnData<'static>>
where
    R: SqlReadBytes + Unpin,
{
    let raw: i64 = match len {
        0 => return Ok(ColumnData::F64(None)),
        4 => i64::from(src.read_i32_le().await?),
        8 => {
            let high = i64::from(src.read_i32_le().await?);
            let low = i64::from(src.read_u32_le().await?);
            (high << 32) | low
        }
        _ => {
            return Err(Error::Protocol(
                format!("money: length of {} is invalid", len).into(),
            ))
        }
    };

    Ok(ColumnData::Numeric(Some(Numeric::new_with_scale(
        i128::from(raw),
        4,
    ))))
}
