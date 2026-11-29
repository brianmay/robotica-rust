use robotica_macro::naive_time_constant;

pub fn main() {
    let midnight = naive_time_constant!(00:00:00);
    let x = naive_time_constant!(01:02:03);
    let max = naive_time_constant!(23:59:59);
}
