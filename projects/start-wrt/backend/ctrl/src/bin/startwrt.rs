use startwrt::bins::MultiExecutable;

fn main() {
    MultiExecutable::default()
        .enable_daemon()
        .enable_cli()
        .enable_fdl_reset()
        .enable_ntp_resolver()
        .set_default("startwrt-cli")
        .execute()
}
