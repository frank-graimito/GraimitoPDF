use std::sync::Arc;

/// Nombre o cadena: bytes tal cual, sin suponer codificación. Clonar no reserva.
pub type Bytes = Arc<[u8]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ref {
    pub num: u32,
    pub r#gen: u16,
}

/// Objeto PDF. Clonar cuesta un contador: los contenedores van compartidos.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Obj {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    /// Sin la barra y con los `#xx` ya decodificados.
    Name(Bytes),
    Str(Bytes),
    Array(Arc<[Obj]>),
    Dict(Arc<Dict>),
    Stream(Arc<Stream>),
    Ref(Ref),
}

impl Obj {
    pub fn name(s: &[u8]) -> Obj {
        Obj::Name(s.into())
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Obj::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// Entero o real.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Obj::Int(n) => Some(*n as f64),
            Obj::Real(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Obj::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&[u8]> {
        match self {
            Obj::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Obj]> {
        match self {
            Obj::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Diccionario, o el de un flujo.
    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Obj::Dict(d) => Some(d),
            Obj::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_stream(&self) -> Option<&Arc<Stream>> {
        match self {
            Obj::Stream(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Option<Ref> {
        match self {
            Obj::Ref(r) => Some(*r),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Obj::Null)
    }
}

/// Diccionario ordenado por clave: búsqueda binaria también con 400.000 claves. Clave repetida: vale la última.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dict(Vec<(Bytes, Obj)>);

impl Dict {
    pub fn from_pairs(mut pairs: Vec<(Bytes, Obj)>) -> Dict {
        if pairs.windows(2).any(|w| w[0].0 >= w[1].0) {
            pairs.sort_by(|a, b| a.0.cmp(&b.0)); // estable: entre iguales se conserva el orden del fichero
            pairs.reverse();
            pairs.dedup_by(|later, kept| later.0 == kept.0); // tras invertir, el primero de cada grupo es el último escrito
            pairs.reverse();
        }
        // Una entrada null equivale a omitir la clave (§7.3.9), también si anuló un valor anterior.
        pairs.retain(|p| !p.1.is_null());
        Dict(pairs)
    }

    pub fn get(&self, key: &[u8]) -> Option<&Obj> {
        self.0.binary_search_by(|(k, _)| (**k).cmp(key)).ok().map(|i| &self.0[i].1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &Obj)> {
        self.0.iter().map(|(k, v)| (&**k, v))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn int(&self, key: &[u8]) -> Option<i64> {
        self.get(key)?.as_int()
    }

    pub fn name(&self, key: &[u8]) -> Option<&[u8]> {
        self.get(key)?.as_name()
    }
}

/// Flujo: diccionario y posición de sus bytes en el fichero. Los datos se piden a `Doc::stream`.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub dict: Arc<Dict>,
    /// Objeto que lo contiene: hace falta para descifrar.
    pub id: Ref,
    pub(crate) start: usize,
    pub(crate) len: usize,
}
