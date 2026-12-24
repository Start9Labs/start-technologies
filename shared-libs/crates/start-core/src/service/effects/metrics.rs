use crate::service::effects::prelude::*;

pub async fn get_system_metrics(context: EffectContext) -> Result<String, Error> {
    let service = context.deref()?;
    let declared = service
        .seed
        .persistent_container
        .s9pk
        .as_manifest()
        .system_metrics;
    crate::system::prometheus::render(&service.seed.ctx, (!declared).then_some(&service.seed.id))
        .await
}
