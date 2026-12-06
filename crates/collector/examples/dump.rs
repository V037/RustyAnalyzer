fn gb(b: u64) -> String {
    format!("{:.2} GiB", b as f64 / (1u64 << 30) as f64)
}
fn mb(b: u64) -> String {
    format!("{:.1}", b as f64 / (1u64 << 20) as f64)
}
fn opt(b: Option<u64>) -> String {
    b.map(gb).unwrap_or_else(|| "n/a".into())
}

fn main() {
    println!("elevated: {}", collector::is_elevated());
    let si = collector::system_info();
    println!("CPU: {} | logical CPUs: {} | NUMA nodes: {}", si.cpu_name, si.logical_cpus, si.numa_nodes);

    let mut ms = collector::MemSampler::new();
    let m = ms.sample();
    println!("\n== Memory ==");
    println!("total {}  avail {}  used {}  load {}%", gb(m.total_phys), gb(m.avail_phys), gb(m.used_phys), m.load_percent);
    println!("commit {} / {}", gb(m.commit_total), gb(m.commit_limit));
    println!("sys cache {}  kernel paged {}  nonpaged {}", gb(m.system_cache), gb(m.kernel_paged), gb(m.kernel_nonpaged));
    println!("standby {}  modified {}  free+zero {}", opt(m.standby), opt(m.modified), opt(m.free_zero));

    println!("\n== DIMM slots ==");
    match collector::read_dimms() {
        Ok(d) => {
            println!("{:<3} {:<14} {:<8} {:<4} {:<4} {:<3} {:>9} {:>6} {:>6} {:<5} {:>5} {:<4} {:<4} {:<14} {:<20} serial",
                "#", "locator", "bank", "sock", "chan", "slt", "size", "MT/s", "cfg", "type", "width", "rank", "reg", "manufacturer", "part");
            for (i, x) in d.iter().enumerate() {
                println!("{:<3} {:<14} {:<8} {:<4} {:<4} {:<3} {:>9} {:>6} {:>6} {:<5} {:>5} {:<4} {:<4} {:<14} {:<20} {}",
                    i, x.device_locator, x.bank_label, x.socket,
                    x.channel.map(|c| c.to_string()).unwrap_or("-".into()),
                    x.slot.map(|c| c.to_string()).unwrap_or("-".into()),
                    if x.populated { gb(x.capacity_bytes) } else { "EMPTY".into() },
                    x.speed_mts, x.configured_speed_mts, x.memory_type, x.data_width_bits, x.ranks, x.registered,
                    x.manufacturer, x.part_number, x.serial_number);
            }
            let pop = d.iter().filter(|x| x.populated).count();
            println!("{} slots, {} populated", d.len(), pop);
        }
        Err(e) => println!("read_dimms error: {e}"),
    }

    println!("\n== Processes ==");
    let mut ps = collector::ProcessSampler::new();
    let _ = ps.sample();
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let mut p = ps.sample();
    println!("{} processes, self cpu {:.1}%", p.len(), ps.self_cpu_percent());
    p.sort_by_key(|x| std::cmp::Reverse(x.working_set));
    println!("{:>6} {:<28} {:>10} {:>10} {:>10} {:>9} {:>6}  path", "pid", "name", "WS MiB", "priv MiB", "peak MiB", "pf/s", "cpu%");
    for x in p.iter().take(20) {
        println!("{:>6} {:<28} {:>10} {:>10} {:>10} {:>9.1} {:>6.1}  {}", x.key.pid, x.name, mb(x.working_set), mb(x.private_bytes),
            mb(x.peak_working_set), x.page_faults_per_sec, x.cpu_percent, x.exe_path.as_deref().unwrap_or("-"));
    }
    let with_path = p.iter().filter(|x| x.exe_path.is_some()).count();
    println!("exe_path resolved for {with_path}/{}", p.len());
}
