use robotica_macro::naive_time_constant;

fn main() {
    naive_time_constant!(-01:02:03);
    naive_time_constant!(01:-01:03);
    naive_time_constant!(01:60:03);
    naive_time_constant!(01:02:-01);
    naive_time_constant!(01:02:60);
    naive_time_constant!(24:00:00);
    naive_time_constant!(1.5:02:60);
    naive_time_constant!(2 days);
    naive_time_constant!(2.5 days);
}
