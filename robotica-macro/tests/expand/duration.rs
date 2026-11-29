use robotica_macro::duration_constant;

pub fn main() {
    let x = duration_constant!(01:02:03);
    let days = duration_constant!(2 days);
    let hours = duration_constant!(3 hours);
    let minutes = duration_constant!(4 minutes);
    let seconds = duration_constant!(5 seconds);
}
