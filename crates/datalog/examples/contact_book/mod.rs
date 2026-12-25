//! Restore the same SQLite catalog and history used by the CLI example.
use mentat_datalog::Db;
use mentat_turso_conn::TursoConn;
use sql_traits::conn::SqlConn;

pub fn open() -> Result<Db<TursoConn>, Box<dyn std::error::Error>> {
    let conn = TursoConn::open(":memory:")?;
    conn.execute_batch(include_str!("../contact_book.sql"))?;
    Ok(Db::open(conn)?)
}

pub fn empty() -> Result<Db<TursoConn>, Box<dyn std::error::Error>> {
    let mut db = open()?;
    db.run("-link(_, _).")?;
    Ok(db)
}
