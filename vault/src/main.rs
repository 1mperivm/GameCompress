fn main() -> anyhow::Result<()> {
    gamevault::run(std::env::args_os().skip(1))
}
