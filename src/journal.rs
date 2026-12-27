//! Small JSONL journals shared by the desktop, CLI and dashboard. All writers
//! serialize on the same lock. Readers skip incomplete trailing records.
use crate::{Json, Result, util::*};
use anyhow::Context;
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::Path,
};
pub fn append(file: &Path, row: &Json) -> Result<()> {
    private_dir(file.parent().context("Missing parent")?)?;
    let _lock = lock(&file.with_extension("lock"))?;
    let mut f = OpenOptions::new().create(true).append(true).open(file)?;
    let mut data = serde_json::to_vec(row)?;
    data.push(b'\n');
    f.write_all(&data)?;
    f.sync_data()?;
    Ok(())
}
pub fn tail_rows(file: &Path, n: usize) -> Result<Vec<Json>> {
    if n == 0 || !file.exists() {
        return Ok(vec![]);
    }
    let mut rows = VecDeque::new();
    for l in BufReader::new(File::open(file)?).lines() {
        if let Ok(v) = serde_json::from_str::<Json>(&l?)
            && v.is_object()
        {
            if rows.len() == n {
                rows.pop_front();
            }
            rows.push_back(v);
        }
    }
    Ok(rows.into())
}
