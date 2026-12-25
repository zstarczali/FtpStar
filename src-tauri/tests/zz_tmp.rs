use ftpstar_lib::archive::*;
#[test]
fn all(){ let d=std::env::var("LD").unwrap();
 for f in std::fs::read_dir(&d).unwrap().map(|f|f.unwrap().path()).filter(|p|p.extension().is_some_and(|e|e.eq_ignore_ascii_case("lha")||e.eq_ignore_ascii_case("lzh"))){
  let o=std::path::Path::new(&d).join("ours").join(f.file_name().unwrap());
  println!("{}: {:?} -> {:?}",f.file_name().unwrap().to_string_lossy(),walk(&f,"").map(|w|(w.len(),w.iter().take(2).map(|x|(x.rel.clone(),x.mtime)).collect::<Vec<_>>())),extract(&f,"",&o)); }}
