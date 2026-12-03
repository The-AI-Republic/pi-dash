//! Call shapes the private overlay (private-pi-dash `rust-cloud`) uses
//! today must keep compiling (PDASHOSS01-407 review): the MCP reader
//! builds `RenderRequest` with its six pre-407 fields, and the MCP write
//! paths call the four-argument `render_write_response`. This test only
//! has to compile; the closures never run.

#[test]
fn pre_407_render_call_shapes_still_compile() {
    let _render_decoded = |pool, row, tz| async move {
        let kept: Vec<String> = Vec::new();
        let request = pidash_sdk::read::RenderRequest {
            field_specs: None,
            kept: &kept,
            expand: &[],
            is_list: true,
            viewer: None,
            web_base: None,
        };
        pidash_sdk::read::render_decoded(pool, row, tz, &request).await
    };
    let _write_response = |pool, current, tz| async move {
        pidash_sdk::read::render_write_response(pool, current, tz, None).await
    };
    let _current_instance = |pool, current, tz| async move {
        pidash_sdk::read::render_current_instance(pool, current, tz, None).await
    };
}
