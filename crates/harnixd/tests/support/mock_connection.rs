use std::{fs, path::Path};

// 连接只写入本次测试的临时用户目录。服务端已经停用请求内的地址覆盖字段。
pub fn configure_mock(rt: &Path, id: &str, url: &str) {
    let user = rt.parent().unwrap();
    fs::create_dir_all(user).unwrap();
    let config = format!(
        r#"[agent]
provider_connections = [{{ id = "{id}", kind = "openai", display_name = "Mock", base_url = "{url}" }}]
"#
    );
    fs::write(user.join("config.toml"), config).unwrap();
}
