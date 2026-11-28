//! Exact npm archives are fetched natively; no credential-bearing package-manager process.
use std::io::{Read, Seek, SeekFrom};
use base64::Engine;
use serde_json::Value;
use sha2::Digest;
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, transport::{ApiRequest, ForgeRequester, download::{self, ByteSelection}}};

fn invalid()->ForgeError {ForgeError::Conflict("The npm registry returned mismatched package metadata or integrity.".into())}
fn storage(_:std::io::Error)->ForgeError {ForgeError::Failed("Native package staging failed.".into())}

pub async fn fetch(client:&(impl ForgeRequester+?Sized),package:&str,version:&str,file:NamedTempFile,cancel:&CancellationToken)->Result<crate::transport::download::PrivateTempFile,ForgeError> {
    let response=client.request(ApiRequest::npm_metadata(package),cancel).await?;
    if response.status!=200 || response.truncation.is_some() {return Err(invalid());}
    let metadata:Value=response.json()?;
    let manifest=metadata["versions"].get(version).ok_or_else(||ForgeError::NotFound("The exact npm version is absent from the bounded registry metadata.".into()))?;
    if manifest["name"].as_str()!=Some(package) || manifest["version"].as_str()!=Some(version) {return Err(invalid());}
    let dist=&manifest["dist"];
    let integrity=Integrity::parse(dist["integrity"].as_str(),dist["shasum"].as_str())?;
    let tarball=dist["tarball"].as_str().filter(|s|s.len()<=16*1024).ok_or_else(invalid)?;
    let path=tarball_path(&client.origin().rest_base,tarball)?;
    let downloaded=download::fetch(client,path,ByteSelection::Archive,file,cancel).await?;
    if downloaded.receipt.status!=200 || downloaded.receipt.truncated {return Err(ForgeError::NotFound("The exact registry tarball is unavailable or incomplete.".into()));}
    let bytes=downloaded.receipt.bytes;
    let cancel=cancel.clone();
    tokio::task::spawn_blocking(move || {
        let mut file=downloaded.file;
        integrity.verify(file.as_file_mut(),bytes,&cancel)?;
        Ok(file)
    }).await.map_err(|_|storage(std::io::Error::other("package worker stopped")))?
}
fn tarball_path(base:&str,tarball:&str)->Result<String,ForgeError> {
    let base=url::Url::parse(&format!("{}/",base.trim_end_matches('/'))).map_err(|_|invalid())?;
    let url=base.join(tarball).map_err(|_|invalid())?;
    if url.origin()!=base.origin() || url.scheme()!=base.scheme() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {return Err(invalid());}
    url.path().strip_prefix(base.path()).filter(|s|!s.is_empty()).map(str::to_owned).ok_or_else(invalid)
}
#[derive(Debug)]
struct Integrity {algorithm:&'static str,expected:Vec<Vec<u8>>}
impl Integrity {
    fn parse(sri:Option<&str>,sha1:Option<&str>)->Result<Self,ForgeError> {
        if let Some(sri)=sri {
            if sri.len()>1024 {return Err(invalid());}
            let mut strongest:Option<(u8,Self)>=None;
            for (index,entry) in sri.split_whitespace().enumerate() {
                if index>=8 {return Err(invalid());}
                let (algorithm,encoded)=entry.split_once('-').ok_or_else(invalid)?;
                let (algorithm,size,rank)=match algorithm {"sha512"=>("sha512",64,4),"sha384"=>("sha384",48,3),"sha256"=>("sha256",32,2),"sha1"=>("sha1",20,1),_=>return Err(invalid())};
                let expected=base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|_|invalid())?;
                if expected.len()!=size {return Err(invalid());}
                match strongest.as_mut() {
                    Some((previous,current)) if rank==*previous=>current.expected.push(expected),
                    Some((previous,_)) if rank<*previous=>{},
                    _=>strongest=Some((rank,Self {algorithm,expected:vec![expected]})),
                }
            }
            return strongest.map(|(_,integrity)|integrity).ok_or_else(invalid);
        }
        let sha1=sha1.filter(|s|s.len()==40 && s.bytes().all(|b|b.is_ascii_hexdigit())).ok_or_else(invalid)?;
        let expected=(0..40).step_by(2).map(|i|u8::from_str_radix(&sha1[i..i+2],16).map_err(|_|invalid())).collect::<Result<_,_>>()?;
        Ok(Self {algorithm:"sha1",expected:vec![expected]})
    }
    fn verify(&self,file:&mut std::fs::File,bytes:u64,cancel:&CancellationToken)->Result<(),ForgeError> {
        match self.algorithm {"sha512"=>hash::<sha2::Sha512>(file,bytes,cancel,&self.expected),"sha384"=>hash::<sha2::Sha384>(file,bytes,cancel,&self.expected),"sha256"=>hash::<sha2::Sha256>(file,bytes,cancel,&self.expected),_=>hash::<sha1::Sha1>(file,bytes,cancel,&self.expected)}
    }
}
fn hash<D:Digest+Default>(file:&mut std::fs::File,expected:u64,cancel:&CancellationToken,integrity:&[Vec<u8>])->Result<(),ForgeError> {
    file.seek(SeekFrom::Start(0)).map_err(storage)?;
    let mut digest=D::default();let mut buffer=[0u8;64*1024];let mut bytes=0u64;
    loop {
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Native package retrieval was cancelled.".into()));}
        let count=file.read(&mut buffer).map_err(storage)?;if count==0 {break;}
        bytes=bytes.checked_add(count as u64).ok_or_else(invalid)?;
        if bytes>expected || bytes>download::ARCHIVE_BYTES as u64 {return Err(invalid());}
        digest.update(&buffer[..count]);
    }
    if bytes!=expected {return Err(invalid());}
    let actual=digest.finalize();
    if !integrity.iter().any(|allowed|actual.as_slice()==allowed.as_slice()) {return Err(invalid());}Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn tarball_destination_preserves_scheme_host_port_and_registry_prefix() {
        let base="https://registry.example:8443/npm/";
        assert_eq!(tarball_path(base,"https://registry.example:8443/npm/pkg.tgz").unwrap(),"pkg.tgz");
        for url in ["http://registry.example:8443/npm/pkg.tgz","https://registry.example:9443/npm/pkg.tgz","https://other.example:8443/npm/pkg.tgz","https://registry.example:8443/other/pkg.tgz"] {assert!(tarball_path(base,url).is_err());}
    }
    #[test]
    fn integrity_is_verified_from_disk_and_cancellation_prevents_handoff() {
        let mut file=NamedTempFile::new().unwrap();file.write_all(b"package").unwrap();
        let sri=format!("sha512-{}",base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(b"package")));
        let integrity=Integrity::parse(Some(&sri),None).unwrap();let cancel=CancellationToken::new();
        integrity.verify(file.as_file_mut(),7,&cancel).unwrap();
        file.as_file_mut().seek(SeekFrom::Start(0)).unwrap();file.write_all(b"changed").unwrap();
        assert!(integrity.verify(file.as_file_mut(),7,&cancel).is_err());
        cancel.cancel();assert!(matches!(integrity.verify(file.as_file_mut(),7,&cancel),Err(ForgeError::Cancelled(_))));
    }
    #[test]
    fn strongest_sri_alternatives_are_or_not_a_weaker_hash_fallback() {
        let mut file=NamedTempFile::new().unwrap();file.write_all(b"package").unwrap();
        let encode=|bytes:&[u8]|base64::engine::general_purpose::STANDARD.encode(bytes);
        let wrong=encode(&[0u8;64]);
        let correct=encode(&sha2::Sha512::digest(b"package"));
        let weaker=encode(&sha2::Sha256::digest(b"package"));
        let cancel=CancellationToken::new();
        let alternatives=format!("sha512-{wrong} sha512-{correct} sha256-{weaker}");
        Integrity::parse(Some(&alternatives),None).unwrap().verify(file.as_file_mut(),7,&cancel).unwrap();
        let no_downgrade=format!("sha256-{weaker} sha512-{wrong}");
        assert!(Integrity::parse(Some(&no_downgrade),None).unwrap().verify(file.as_file_mut(),7,&cancel).is_err());
    }
}
