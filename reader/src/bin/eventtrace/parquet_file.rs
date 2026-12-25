//! One Parquet file, written a row at a time: its rows are kept as columns until they fill a block, a Parquet row
//! group, which is then written.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;

use eventtrace_reader::{Error, Result};
use parquet::basic::{Compression, Encoding, LogicalType, Repetition, Type as Physical, ZstdLevel};
use parquet::data_type::{BoolType, ByteArray, ByteArrayType, DataType, Int64Type};
use parquet::errors::ParquetError;
use parquet::file::properties::{WriterProperties, WriterVersion};
use parquet::file::writer::{SerializedColumnWriter, SerializedFileWriter};
use parquet::schema::types::{ColumnPath, Type};

use crate::output;

/// Rows in a block. A query skips the blocks whose range of a column cannot match, and reads blocks in parallel.
const BLOCK_ROWS: usize = 122_880;

/// What a column holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    /// An unsigned 64-bit integer whose values repeat, such as a PC.
    Unsigned,
    /// An unsigned 64-bit integer whose values mostly rise down the table, such as a cycle or an ID, which is stored
    /// as differences.
    Rising,
    Signed,
    Text,
}

/// A column: its name, what it holds, and whether a row may leave it empty.
pub struct Column {
    pub name: String,
    pub kind: Kind,
    pub nullable: bool,
}

impl Column {
    /// A column that every row fills.
    pub fn new(name: &str, kind: Kind) -> Self {
        Column { name: name.to_string(), kind, nullable: false }
    }

    /// A column that a row may leave empty.
    pub fn nullable(name: &str, kind: Kind) -> Self {
        Column { name: name.to_string(), kind, nullable: true }
    }
}

/// One row's value in one column.
pub enum Cell {
    Empty,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    Text(ByteArray),
}

/// The block's present values of one column. Parquet stores an unsigned integer as the signed one of the same bits.
enum Values {
    Bool(Vec<bool>),
    Integer(Vec<i64>),
    Text(Vec<ByteArray>),
}

/// The block's part of one column.
struct Buffer {
    values: Values,
    /// For a nullable column, 1 for each row with a value and 0 for each without.
    present: Option<Vec<i16>>,
}

/// A Parquet file being written.
pub struct ParquetFile {
    writer: SerializedFileWriter<BufWriter<File>>,
    buffers: Vec<Buffer>,
    /// Rows in the block so far.
    rows: usize,
}

/// A failed write of a Parquet file as a message for the user.
fn error(e: ParquetError) -> Error {
    Error(format!("cannot write the output: {e}"))
}

impl ParquetFile {
    /// The file at `path`, created with `columns` and no rows yet.
    pub fn create(path: &Path, columns: Vec<Column>) -> Result<Self> {
        let mut properties = WriterProperties::builder()
            .set_writer_version(WriterVersion::PARQUET_2_0)
            .set_compression(Compression::ZSTD(ZstdLevel::default()));
        let (mut fields, mut buffers) = (Vec::new(), Vec::new());
        for column in columns {
            let (physical, logical, values) = match column.kind {
                Kind::Bool => (Physical::BOOLEAN, None, Values::Bool(Vec::new())),
                Kind::Unsigned | Kind::Rising => {
                    (Physical::INT64, Some(LogicalType::integer(64, false)), Values::Integer(Vec::new()))
                }
                Kind::Signed => (Physical::INT64, Some(LogicalType::integer(64, true)), Values::Integer(Vec::new())),
                Kind::Text => (Physical::BYTE_ARRAY, Some(LogicalType::String), Values::Text(Vec::new())),
            };
            if column.kind == Kind::Rising {
                let path = ColumnPath::new(vec![column.name.clone()]);
                properties = properties
                    .set_column_dictionary_enabled(path.clone(), false)
                    .set_column_encoding(path, Encoding::DELTA_BINARY_PACKED);
            }
            let repetition = if column.nullable { Repetition::OPTIONAL } else { Repetition::REQUIRED };
            let field = Type::primitive_type_builder(&column.name, physical)
                .with_repetition(repetition)
                .with_logical_type(logical)
                .build()
                .map_err(error)?;
            fields.push(Arc::new(field));
            buffers.push(Buffer { values, present: column.nullable.then(Vec::new) });
        }
        let schema = Type::group_type_builder("row").with_fields(fields).build().map_err(error)?;
        let writer = SerializedFileWriter::new(output::create(path)?, Arc::new(schema), Arc::new(properties.build()))
            .map_err(error)?;
        Ok(ParquetFile { writer, buffers, rows: 0 })
    }

    /// Adds a row, one cell for each column in order.
    pub fn row(&mut self, cells: impl IntoIterator<Item = Cell>) -> Result<()> {
        let mut filled = 0;
        for (cell, buffer) in cells.into_iter().zip(&mut self.buffers) {
            buffer.push(cell);
            filled += 1;
        }
        assert_eq!(filled, self.buffers.len(), "a row has a cell for each column");
        self.rows += 1;
        if self.rows == BLOCK_ROWS { self.write_block() } else { Ok(()) }
    }

    /// Writes the last rows and the file's footer, without which the file cannot be read.
    pub fn finish(mut self) -> Result<()> {
        if self.rows > 0 {
            self.write_block()?;
        }
        self.writer.close().map_err(error)?;
        Ok(())
    }

    fn write_block(&mut self) -> Result<()> {
        let mut block = self.writer.next_row_group().map_err(error)?;
        for buffer in &mut self.buffers {
            let column = block.next_column().map_err(error)?.expect("the schema has a column for each buffer");
            buffer.write(column).map_err(error)?;
        }
        block.close().map_err(error)?;
        self.rows = 0;
        Ok(())
    }
}

impl Buffer {
    fn push(&mut self, cell: Cell) {
        if let Some(present) = &mut self.present {
            present.push(!matches!(cell, Cell::Empty) as i16);
        }
        match (&mut self.values, cell) {
            (Values::Bool(values), Cell::Bool(v)) => values.push(v),
            (Values::Integer(values), Cell::Unsigned(v)) => values.push(v as i64),
            (Values::Integer(values), Cell::Signed(v)) => values.push(v),
            (Values::Text(values), Cell::Text(v)) => values.push(v),
            (_, Cell::Empty) => assert!(self.present.is_some(), "only a nullable column has empty cells"),
            _ => panic!("a cell is of its column's kind"),
        }
    }

    /// Writes the values as the block's `column`, and empties the buffer.
    fn write(&mut self, mut column: SerializedColumnWriter) -> std::result::Result<(), ParquetError> {
        fn batch<T: DataType>(
            column: &mut SerializedColumnWriter,
            values: &mut Vec<T::T>,
            present: Option<&[i16]>,
        ) -> std::result::Result<(), ParquetError> {
            column.typed::<T>().write_batch(values, present, None)?;
            values.clear();
            Ok(())
        }
        let present = self.present.as_deref();
        match &mut self.values {
            Values::Bool(values) => batch::<BoolType>(&mut column, values, present)?,
            Values::Integer(values) => batch::<Int64Type>(&mut column, values, present)?,
            Values::Text(values) => batch::<ByteArrayType>(&mut column, values, present)?,
        }
        if let Some(present) = &mut self.present {
            present.clear();
        }
        column.close()
    }
}
