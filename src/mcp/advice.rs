use super::schema;
use crate::{Error, Result, hash::sha256, staging, store::Store};
use serde_json::Value;

fn common(task: &Value, args: &Value) -> Result<()> {
    if task["kind"] != "advise"
        || task["mode"] != args["mode"]
        || !schema::valid(&schema::advice(), args)
    {
        return Err(Error(2, "Invalid advice result schema or task mode"));
    }
    if args["mode"] == "plan"
        && (!args["patch"].as_str().unwrap_or("").is_empty() || args.get("patchReceipt").is_some())
    {
        return Err(Error(2, "Plan cannot contain a patch"));
    }
    Ok(())
}
pub(super) fn validate_input(task: &Value, args: &Value) -> Result<()> {
    common(task, args)?;
    if args["mode"] == "patch" && !matches!(args["patch"].as_str(), None | Some("" | "@staged")) {
        return Err(Error(
            2,
            "Use advise_stage_edits instead of a handwritten patch",
        ));
    }
    Ok(())
}
pub(crate) fn validate_advice(store: &Store, task: &Value, args: &Value) -> Result<()> {
    common(task, args)?;
    if args["mode"] == "patch" {
        verify(store, task, args)?;
    }
    Ok(())
}
pub(crate) fn verify(store: &Store, task: &Value, args: &Value) -> Result<()> {
    let receipt = &args["patchReceipt"];
    let patch = args["patch"].as_str().ok_or(Error(2, "Missing patch"))?;
    let dir = staging::directory(store, task)?;
    let manifest = staging::manifest(&dir, task)?;
    if manifest["sealed"] != true
        || manifest["patchReceipt"] != *receipt
        || receipt["baseFiles"] != manifest["baseFiles"]
        || receipt["targetFiles"] != manifest["workFiles"]
        || receipt["baseHead"] != task["head"]
        || receipt["taskId"] != task["taskId"]
        || receipt["generatedBy"] != "staging_git_diff_v2"
        || receipt["replayVerified"] != true
        || receipt["patchSha256"] != sha256(patch.as_bytes())
        || patch.is_empty()
    {
        return Err(Error(2, "INVALID_PATCH_RECEIPT"));
    }
    Ok(())
}
