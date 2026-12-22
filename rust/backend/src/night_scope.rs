//! Operator selection for a maintenance run. Never infer a season from HTTP failures.
use std::env;

pub(crate) fn offseason() -> bool {
    env::var("TARKOVSTATS_NIGHT_SCOPE").as_deref() == Ok("offseason")
}

pub(crate) fn validate() -> Result<(), ()> {
    if env::var_os("TARKOVSTATS_NIGHT_SCOPE").is_none()
        || (offseason()
            && env::var("SEASONAL_ENABLED").as_deref() == Ok("false")
            && env::var_os("SEASONAL_CYCLE_ID").is_none()
            && env::var("TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY").as_deref() == Ok("disabled"))
    {
        Ok(())
    } else {
        Err(())
    }
}
