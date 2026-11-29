use robotica_macro::naive_time_constant;
pub fn main() {
    let midnight = match chrono::NaiveTime::from_num_seconds_from_midnight_opt(0u32, 0) {
        Some(time) => time,
        None => {
            ::core::panicking::panic_fmt(format_args!("Invalid time"));
        }
    };
    let x = match chrono::NaiveTime::from_num_seconds_from_midnight_opt(3723u32, 0) {
        Some(time) => time,
        None => {
            ::core::panicking::panic_fmt(format_args!("Invalid time"));
        }
    };
    let max = match chrono::NaiveTime::from_num_seconds_from_midnight_opt(86399u32, 0) {
        Some(time) => time,
        None => {
            ::core::panicking::panic_fmt(format_args!("Invalid time"));
        }
    };
}
