mod tickets;
fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if let [cmd, id, title] = args.as_slice()
        && cmd == "create"
    {
        println!("{}", tickets::create(id, title).json());
        return;
    }
    eprintln!("usage: create ID TITLE");
    std::process::exit(2);
}
