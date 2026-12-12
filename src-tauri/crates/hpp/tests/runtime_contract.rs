use hghub_hpp::PluginManager;
use serde_json::json;

#[tokio::test]
async fn runtime_errors_logging_and_snapshots_follow_contract() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(dir.path().into()).unwrap();
    let source = r#"
      export const meta={id:'fixture.contract',name:'Runtime contract',version:'1.0.0',protocol:1};
      export default hg=>({
        media:{getDetail(){},resolvePlayback(){}},
        search:{async search({query}){
          if(query==='errors') {
            const a=new hg.PluginError('NETWORK');
            const b=new hg.PluginError('NOT_FOUND');
            const c=new hg.PluginError('NETWORK','x',{retryable:false});
            const d=new hg.PluginError('unknown','not a public message');
            return {items:[{id:'x',title:JSON.stringify([a.retryable,b.retryable,c.retryable,d.code,d.message])}]};
          }
          if(query==='logs') {console.log({hello:'world'},new Uint8Array([1,2]));hg.log.info('界'.repeat(2048));}
          if(query==='snapshot') {try{hg.env.features.push('fake');}catch{};try{hg.env.app.version='fake';}catch{};return {items:[{id:'x',title:JSON.stringify({app:hg.env.app,features:hg.env.features})}]};}
          if(query==='invalid') return {items:[{id:'x',title:'x'}],bad:()=>{}};
          if(query==='private') return {items:[{id:'x',title:JSON.stringify(Object.getOwnPropertyNames(globalThis).filter(k=>k.startsWith('__hpp')))}]};
          if(query==='atob') {const text=Array.from({length:70000},(_,i)=>String.fromCharCode(i&255)).join('');const decoded=atob(btoa(text));return {items:[{id:'x',title:JSON.stringify([decoded.length,decoded===text])}]};}
          if(query==='hex') {const codes=['+f','+0+1','0a','0g'].map(t=>{try{return Array.from(hg.codec.hexDecode(t)).join();}catch(e){return e.code;}});return {items:[{id:'x',title:JSON.stringify(codes)}]};}
          if(query==='textview') {const buf=new TextEncoder().encode('xxhixx').buffer;const d=new TextDecoder();return {items:[{id:'x',title:JSON.stringify([d.decode(new DataView(buf,2,2)),d.decode(new Int8Array(buf,2,2)),d.decode(buf)])}]};}
          if(query==='sparse') {try{await hg.storage.set('sparse',Array(2));}catch(e){return {items:[{id:'x',title:e.code}]};}}
          return {items:[]};
        }}
      });"#;
    assert_eq!(
        manager
            .import_code(source.into(), None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"errors"}),
            "errors".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        value["items"][0]["title"],
        r#"[true,false,false,"INTERNAL","插件出错"]"#
    );
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"snapshot"}),
            "snapshot".into(),
        )
        .await
        .unwrap();
    let env: serde_json::Value =
        serde_json::from_str(value["items"][0]["title"].as_str().unwrap()).unwrap();
    assert_eq!(env["app"]["version"], "0.0.1");
    assert!(!env["features"].as_array().unwrap().contains(&json!("fake")));
    manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"logs"}),
            "logs".into(),
        )
        .await
        .unwrap();
    let failure = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"invalid"}),
            "invalid".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.code, "INTERNAL");
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"private"}),
            "private".into(),
        )
        .await
        .unwrap();
    assert_eq!(value["items"][0]["title"], "[]");
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"sparse"}),
            "sparse".into(),
        )
        .await
        .unwrap();
    assert_eq!(value["items"][0]["title"], "INVALID_ARGUMENT");
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"atob"}),
            "atob".into(),
        )
        .await
        .unwrap();
    assert_eq!(value["items"][0]["title"], "[70000,true]");
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"hex"}),
            "hex".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        value["items"][0]["title"],
        r#"["INVALID_ARGUMENT","INVALID_ARGUMENT","10","INVALID_ARGUMENT"]"#
    );
    let value = manager
        .call(
            "fixture.contract",
            "search.search",
            json!({"query":"textview"}),
            "textview".into(),
        )
        .await
        .unwrap();
    assert_eq!(value["items"][0]["title"], r#"["hi","hi","xxhixx"]"#);
    let logs = manager.logs("fixture.contract").await.unwrap();
    assert!(logs.iter().any(|line| line["text"]
        .as_str()
        .is_some_and(|text| text.contains("world") && text.contains("Uint8Array(2)"))));
    assert!(logs
        .iter()
        .all(|line| line["text"].as_str().unwrap_or("").len() <= 2048));
}

#[tokio::test]
async fn url_search_and_hash_follow_whatwg() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(dir.path().into()).unwrap();
    let source = r#"
      export const meta={id:'fixture.url',name:'URL contract',version:'1.0.0',protocol:1};
      export default ()=>({
        media:{getDetail(){},resolvePlayback(){}},
        search:{async search(){
          const emptyQ=new URL('https://example.com/?');
          const emptyH=new URL('https://example.com/#');
          const u=new URL('https://example.com/?a=1#x');
          u.search='??a=1'; const q2=u.search;
          u.search='?'; const qEmpty=[u.search,u.href];
          u.search=''; const qCleared=u.href;
          u.hash='##top'; const h2=u.hash;
          u.hash='#'; const hEmpty=[u.hash,u.href];
          u.hash=''; const hCleared=u.href;
          return {items:[{id:'x',title:JSON.stringify([emptyQ.search,emptyH.hash,q2,qEmpty,qCleared,h2,hEmpty,hCleared])}]};
        }}
      });"#;
    assert_eq!(
        manager
            .import_code(source.into(), None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let value = manager
        .call(
            "fixture.url",
            "search.search",
            json!({"query":"url"}),
            "url".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        value["items"][0]["title"],
        r###"["","","??a=1",["","https://example.com/?#x"],"https://example.com/#x","##top",["","https://example.com/#"],"https://example.com/"]"###
    );
}

#[tokio::test]
async fn url_host_setter_keeps_port_when_value_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(dir.path().into()).unwrap();
    let source = r#"
      export const meta={id:'fixture.urlhost',name:'URL host contract',version:'1.0.0',protocol:1};
      export default ()=>({
        media:{getDetail(){},resolvePlayback(){}},
        search:{async search(){
          const kept=new URL('http://a.com:8080/p'); kept.host='b.com';
          const replaced=new URL('http://a.com:8080/p'); replaced.host='b.com:90';
          const defaulted=new URL('http://a.com:8080/p'); defaulted.host='b.com:80';
          return {items:[{id:'x',title:JSON.stringify([kept.href,replaced.href,defaulted.href])}]};
        }}
      });"#;
    assert_eq!(
        manager
            .import_code(source.into(), None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let value = manager
        .call(
            "fixture.urlhost",
            "search.search",
            json!({"query":"url"}),
            "url".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        value["items"][0]["title"],
        r#"["http://b.com:8080/p","http://b.com:90/p","http://b.com/p"]"#
    );
}

#[tokio::test]
async fn decode_text_does_not_bom_sniff_other_encodings() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(dir.path().into()).unwrap();
    let source = r#"
      export const meta={id:'fixture.decode',name:'Decode contract',version:'1.0.0',protocol:1};
      export default hg=>({
        media:{getDetail(){},resolvePlayback(){}},
        search:{async search(){
          const gbk=new TextDecoder('gbk').decode(new Uint8Array([0xef,0xbb,0xbf,0xb5]));
          const gbkCodec=hg.codec.decodeText(new Uint8Array([0xef,0xbb,0xbf,0xb5]),'gbk');
          const utf8=new TextDecoder('utf-8').decode(new Uint8Array([0xff,0xfe,0x61,0x00]));
          const utf8Bom=new TextDecoder('utf-8').decode(new Uint8Array([0xef,0xbb,0xbf,0x68,0x69]));
          return {items:[{id:'x',title:JSON.stringify([gbk,gbkCodec,utf8,utf8Bom])}]};
        }}
      });"#;
    assert_eq!(
        manager
            .import_code(source.into(), None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let value = manager
        .call(
            "fixture.decode",
            "search.search",
            json!({"query":"decode"}),
            "decode".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        value["items"][0]["title"],
        json!(["锘康", "锘康", "\u{FFFD}\u{FFFD}a\u{0000}", "hi"]).to_string()
    );
}

#[tokio::test]
async fn url_port_setter_follows_whatwg() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(dir.path().into()).unwrap();
    let source = r#"
      export const meta={id:'fixture.urlport',name:'URL port contract',version:'1.0.0',protocol:1};
      export default ()=>({
        media:{getDetail(){},resolvePlayback(){}},
        search:{async search(){
          const out=[];
          for(const value of ['8080abc','8080/x','abc','65536','','443']){
            const u=new URL('https://example.com:81/p');
            u.port=value; out.push(u.href);
          }
          return {items:[{id:'x',title:JSON.stringify(out)}]};
        }}
      });"#;
    assert_eq!(
        manager
            .import_code(source.into(), None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let value = manager
        .call(
            "fixture.urlport",
            "search.search",
            json!({"query":"url"}),
            "url".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        value["items"][0]["title"],
        r#"["https://example.com:8080/p","https://example.com:8080/p","https://example.com:81/p","https://example.com:81/p","https://example.com/p","https://example.com/p"]"#
    );
}
