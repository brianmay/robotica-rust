use robotica_macro::duration_constant;

fn main() {
    duration_constant!(-01:02:03);
    duration_constant!(01:-01:03);
    duration_constant!(01:60:03);
    duration_constant!(01:02:-01);
    duration_constant!(01:02:60);
    duration_constant!(1.5:02:60);
    duration_constant!(-2 days);
    duration_constant!(-3 hours);
    duration_constant!(-4 minutes);
    duration_constant!(2.5 days);
}
