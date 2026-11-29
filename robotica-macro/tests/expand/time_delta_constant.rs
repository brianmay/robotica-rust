use robotica_macro::time_delta_constant;

pub fn main() {
    let x = time_delta_constant!(01:02:03);
    let x = time_delta_constant!(-01:02:03);
    let days = time_delta_constant!(2 days);
    let hours = time_delta_constant!(3 hours);
    let minutes = time_delta_constant!(4 minutes);
    let neg_days = time_delta_constant!(-2 days);
    let neg_hours = time_delta_constant!(-3 hours);
    let neg_minutes = time_delta_constant!(-4 minutes);
}
