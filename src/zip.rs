//! Un ZIP con un solo archivo dentro, escrito según llegan los datos.
use flate2::{write::DeflateEncoder, Compression, Crc};
use std::{
    fs::File,
    io::{BufWriter, Error, Result, Seek, SeekFrom, Write},
};

pub struct Zip {
    w: DeflateEncoder<BufWriter<File>>,
    name: String,
    crc: Crc,
    size: u64,
}

impl Zip {
    pub fn new(f: File, name: &str) -> Result<Zip> {
        let mut w = BufWriter::new(f);
        // El tamaño y la suma no se saben hasta el final: se rellenan entonces
        w.write_all(&entry(&[0x50, 0x4b, 3, 4], name, 0, 0, 0))?;
        w.write_all(name.as_bytes())?;
        Ok(Zip { w: DeflateEncoder::new(w, Compression::default()), name: name.into(), crc: Crc::new(), size: 0 })
    }

    pub fn finish(self) -> Result<()> {
        let mut w = self.w.finish()?;
        let end = w.stream_position()?;
        let start = 30 + self.name.len() as u64;
        // shortcut: sin ZIP64 el límite es 4 GB, ampliarlo si alguien exporta más comprimido
        let small = |n: u64| u32::try_from(n).map_err(|_| Error::other("un ZIP no admite más de 4 GB. Guárdalo como archivo .sql"));
        let (crc, packed, size, at) = (self.crc.sum(), small(end - start)?, small(self.size)?, small(end)?);
        let mut dir = entry(&[0x50, 0x4b, 1, 2, 20, 0], &self.name, crc, packed, size);
        dir.extend([0; 14]); // sin comentario ni atributos, y la entrada empieza en 0
        dir.extend(self.name.as_bytes());
        w.write_all(&dir)?;
        w.write_all(&[0x50, 0x4b, 5, 6, 0, 0, 0, 0, 1, 0, 1, 0])?;
        w.write_all(&(dir.len() as u32).to_le_bytes())?;
        w.write_all(&at.to_le_bytes())?;
        w.write_all(&[0, 0])?;
        w.seek(SeekFrom::Start(0))?;
        w.write_all(&entry(&[0x50, 0x4b, 3, 4], &self.name, crc, packed, size))?;
        w.flush()
    }
}

/// Lo que comparten la cabecera del archivo y la del índice: versión 2.0, nombre en UTF-8, DEFLATE y fecha 1/1/1980.
fn entry(sign: &[u8], name: &str, crc: u32, packed: u32, size: u32) -> Vec<u8> {
    let mut b = sign.to_vec();
    b.extend([20, 0, 0, 8, 8, 0, 0, 0, 0x21, 0]);
    for n in [crc, packed, size] {
        b.extend(n.to_le_bytes());
    }
    b.extend((name.len() as u16).to_le_bytes());
    b.extend([0, 0]);
    b
}

impl Write for Zip {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let n = self.w.write(b)?;
        self.crc.update(&b[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        self.w.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn holds_the_file() {
        let f = std::env::temp_dir().join(format!("castorsin-{}.zip", uuid::Uuid::new_v4()));
        let text = "INSERT INTO `año` VALUES (1);\n".repeat(5000);
        let mut z = Zip::new(File::create(&f).unwrap(), "año.sql").unwrap();
        z.write_all(text.as_bytes()).unwrap();
        z.finish().unwrap();
        let b = std::fs::read(&f).unwrap();
        let n = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let start = 30 + "año.sql".len();
        let mut back = String::new();
        flate2::read::DeflateDecoder::new(&b[start..start + n(18)]).read_to_string(&mut back).unwrap();
        assert_eq!((back == text, n(22)), (true, text.len()));
        // El índice empieza donde dice el final, y repite la cabecera
        let dir = n(b.len() - 6);
        assert_eq!((&b[dir..dir + 4], &b[dir + 6..dir + 32]), (&[0x50, 0x4b, 1, 2][..], &b[4..30]));
        // Lo abre también el tar de Windows
        #[cfg(windows)]
        assert!(std::process::Command::new("tar").arg("-tf").arg(&f).output().unwrap().status.success());
        std::fs::remove_file(f).unwrap();
    }
}
