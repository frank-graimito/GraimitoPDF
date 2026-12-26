use std::fmt;

/// Error limpio. Un PDF hostil acaba siempre aquí, nunca en una señal ni en un `abort`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// El fichero no cumple la sintaxis y no se ha podido recuperar.
    Syntax(&'static str),
    /// Válido, pero aún sin implementar.
    Unsupported(&'static str),
    /// Se ha pasado un límite de memoria, profundidad o trabajo.
    Limit(&'static str),
    Io(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax(m) => write!(f, "sintaxis: {m}"),
            Error::Unsupported(m) => write!(f, "sin soporte: {m}"),
            Error::Limit(m) => write!(f, "límite: {m}"),
            Error::Io(m) => write!(f, "lectura: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}
