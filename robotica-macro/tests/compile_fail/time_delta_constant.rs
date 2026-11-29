use robotica_macro::time_delta_constant;

fn main() {
    time_delta_constant!(01:-01:03);
    time_delta_constant!(01:60:03);
    time_delta_constant!(01:02:-01);
    time_delta_constant!(01:02:60);
    time_delta_constant!(1.5:02:60);
    time_delta_constant!(2.5 days);
}
