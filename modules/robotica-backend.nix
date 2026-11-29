{ self }:
{
  lib,
  pkgs,
  config,
  ...
}:
let
  inherit (lib)
    types
    boolToString
    mkOption
    mkEnableOption
    mkIf
    ;

  cfg = config.services.robotica-backend;

  system = pkgs.stdenv.hostPlatform.system;
  robotica-backend = self.packages.${system}.robotica-backend;
  robotica-frontend = self.packages.${system}.robotica-frontend;

  # Regexes mirror `validate_string` in robotica-common/src/robotica/entities.rs.
  # Keep these in sync if the Rust validation rules change.
  id_type = types.strMatching "^[_A-Za-z0-9-]+$";
  id_with_room_type = types.strMatching "^[_A-Za-z0-9-]+/[_A-Za-z0-9-]+$";

  robotica_config = pkgs.writeTextFile {
    name = "robotica-backend-config";
    text = lib.generators.toYAML { } cfg.config;
  };

  # Dummy secrets for the build time configuration check. The real
  # secrets file is only decrypted at activation time (e.g. by agenix),
  # so the check instead merges dummy values for the fields that this
  # module does not generate and that deployments provide via the
  # secrets file.
  #
  # Each section must be complete: if a deployment does not configure a
  # section at all, the dummy section stands alone in the merged
  # configuration and must still parse.
  default_check_secrets = pkgs.writeTextFile {
    name = "robotica-backend-check-secrets.yaml";
    text = ''
      database_url: "postgresql://check:check@localhost/check"
      mqtt:
        host: "localhost"
        port: 1883
      influxdb:
        url: "http://localhost:8086"
        token: "check"
        database: "check"
      amber:
        token: "psk_check"
        site_id: "check"
      http:
        root_url: "https://check.invalid/"
        static_path: "/check"
        session_secret: "check"
        oidc_discovery_url: "https://check.invalid"
        oidc_client_id: "check"
        oidc_client_secret: "check"
        oidc_scopes: "openid"
        http_listener: "[::]:4000"
        instance: "check"
    '';
  };

  # The service script. Its build first validates the generated
  # configuration with `robotica-backend lint` (merging
  # `config_check_secrets`, standing in for the secrets file), so a
  # broken configuration fails the nix build instead of the service at
  # runtime.
  wrapper =
    let
      service = pkgs.writeShellScriptBin "robotica-backend" ''
        export RUST_LOG=info
        export ROBOTICA_DEBUG="${boolToString (cfg.debug)}"
        export CONFIG_FILE="${robotica_config}"
        export SECRETS_FILE="${cfg.secrets}"

        mkdir -p "${cfg.data_dir}"
        mkdir -p "${cfg.data_dir}/state"
        exec "${robotica-backend}/bin/robotica-backend"
      '';
    in
    pkgs.runCommand "robotica-backend-wrapper" { } ''
      export SECRETS_FILE="${cfg.config_check_secrets}"
      ${robotica-backend}/bin/robotica-backend lint ${robotica_config}

      mkdir -p $out/bin
      cp ${service}/bin/robotica-backend $out/bin/robotica-backend
    '';

  executor_type = types.submodule {
    options = {
      instance = mkOption { type = types.str; };
      classifications_file = mkOption { type = types.path; };
      schedule_file = mkOption { type = types.path; };
      sequences_file = mkOption { type = types.path; };
    };
  };

  http_type = types.submodule {
    options = {
      instance = mkOption { type = types.str; };
      root_url = mkOption { type = types.str; };
      static_path = mkOption {
        type = types.path;
        default = "${robotica-frontend}";
      };
      http_listener = mkOption {
        type = types.str;
        default = "[::]:4000";
      };
    };
  };

  persistent_state_type = types.submodule {
    options = {
      state_path = mkOption {
        type = types.path;
        default = "${cfg.data_dir}/state";
      };
    };
  };

  reminders_type = types.submodule {
    options = {
      repeat_interval_minutes = mkOption {
        type = types.ints.positive;
        default = 5;
        description = "How often active reminders are sent, in minutes.";
      };
    };
  };

  logging_remote_type = types.submodule {
    options = {
      endpoint = mkOption { type = types.str; };
      organization = mkOption { type = types.str; };
      stream_name = mkOption { type = types.str; };
    };
  };

  logging_type = types.submodule {
    options = {
      deployment_environment = mkOption { type = types.str; };
      remote = mkOption {
        type = lib.types.nullOr logging_remote_type;
        default = null;
      };
    };
  };

  teslamate_type = types.submodule {
    options = {
      url = mkOption { type = types.str; };
    };
  };

  tesla_audience_type = types.submodule {
    options = {
      errors = mkOption { type = types.str; };
      locations = mkOption { type = types.str; };
      doors = mkOption { type = types.str; };
      charging = mkOption { type = types.str; };
      private = mkOption { type = types.str; };
    };
  };

  car_type = types.submodule {
    options = {
      id = mkOption { type = id_type; };
      make = mkOption { type = types.enum [ "tesla" ]; };
      name = mkOption { type = types.str; };
      teslamate_id = mkOption { type = types.number; };
      tesla_id = mkOption { type = types.number; };
      teslamate = mkOption { type = teslamate_type; };
      audience = mkOption { type = tesla_audience_type; };
      arrival_radius_m = mkOption {
        type = types.float;
        default = 0.0;
        description = "Extra padding in metres added to zone boundaries when testing arrival. Default 0.0 suits high-accuracy Tesla GPS.";
      };
      exit_radius_m = mkOption {
        type = types.float;
        default = 10.0;
        description = "Extra padding in metres for exit hysteresis. Prevents flapping near zone edges.";
      };
      expensive_price_threshold = mkOption {
        type = types.float;
        default = 25.0;
        description = "Price in cents per kWh above which charging on manual charge is alerted on.";
      };
    };
  };

  lifx_type = types.submodule {
    options = {
      broadcast = mkOption { type = types.str; };
    };
  };

  color_type = types.submodule {
    options = {
      hue = mkOption { type = types.float; };
      saturation = mkOption { type = types.float; };
      brightness = mkOption { type = types.float; };
      kelvin = mkOption { type = types.number; };
    };
  };

  power_color_type = types.submodule {
    options = {
      power = mkOption {
        type = types.enum [
          "on"
          "off"
        ];
      };
      single = mkOption { type = color_type; };
    };
  };

  light_device_type = types.submodule {
    options = {
      type = mkOption {
        type = types.enum [
          "lifx"
          "debug"
        ];
      };
      lifx_id = mkOption { type = types.number; };
    };
  };

  light_scene_type = types.submodule {
    options = {
      type = mkOption { type = types.enum [ "fixed_color" ]; };
      value = mkOption { type = power_color_type; };
    };
  };

  light_type = types.submodule {
    options = {
      id = mkOption { type = id_with_room_type; };
      device = mkOption { type = light_device_type; };
      scenes = mkOption {
        type = types.attrsOf light_scene_type;
        default = { };
      };
      flash_color = mkOption { type = power_color_type; };
      fixed_brightness = mkOption {
        type = lib.types.nullOr types.float;
        default = null;
      };
    };
  };

  split_type = types.submodule {
    options = {
      id = mkOption { type = id_with_room_type; };
      scenes = mkOption {
        type = types.attrsOf light_scene_type;
        default = { };
      };
      flash_color = mkOption { type = power_color_type; };
      begin = mkOption { type = types.number; };
      number = mkOption { type = types.number; };
    };
  };

  strip_type = types.submodule {
    options = {
      id = mkOption { type = id_with_room_type; };
      device = mkOption { type = light_device_type; };
      number_of_lights = mkOption { type = types.number; };
      splits = mkOption { type = types.listOf split_type; };
      fixed_brightness = mkOption {
        type = lib.types.nullOr types.float;
        default = null;
      };
    };
  };

  metric_type = types.submodule {
    options = {
      mqtt_topic = mkOption { type = types.str; };
      influx_topic = mkOption { type = types.str; };
      endpoints = mkOption {
        type = types.listOf types.ints.unsigned;
        default = [ 0 ];
        description = "Z-Wave endpoints monitored by zwave_switch metrics: single outlets use the root endpoint (0), powerboards one per socket. Ignored by other metric types.";
      };
      metric_type = mkOption {
        type = types.enum [
          "shelly_switch_status"
          "shelly_notify"
          "fish_tank"
          "zwave_switch"
          "anavi_temperature"
          "anavi_humidity"
          "zwave_f64"
          "zwave_u8"
          "climacontrol_ac"
        ];
      };
    };
  };

  open_epaper_link_sensor_type = types.submodule {
    options = {
      label = mkOption { type = types.str; };
      topic = mkOption { type = types.str; };
      unit = mkOption {
        type = lib.types.nullOr types.str;
        default = null;
      };
    };
  };

  # A display, tagged by `type`. The fields of the other variant are
  # ignored by the Rust deserializer, so only the fields of the
  # configured variant need to be set (the build time configuration
  # check rejects a display that is missing a required field).
  open_epaper_link_display_type = types.submodule {
    options = {
      type = mkOption {
        type = types.enum [
          "locations"
          "sensors"
        ];
      };
      mac = mkOption { type = types.str; };
      id = mkOption {
        type = lib.types.nullOr id_type;
        default = null;
        description = "For a locations display: the id of the tracked object, subscribing to robotica/state/{id}/locations.";
      };
      name = mkOption {
        type = lib.types.nullOr types.str;
        default = null;
        description = "For a sensors display: the title shown on the tag.";
      };
      sensors = mkOption {
        type = types.listOf open_epaper_link_sensor_type;
        default = [ ];
        description = "For a sensors display: the sensors to show.";
      };
      rate_limit_secs = mkOption {
        type = types.ints.positive;
        default = 300;
        description = "Minimum interval between display updates in seconds; limits tag battery drain.";
      };
    };
  };

  open_epaper_link_type = types.submodule {
    options = {
      url = mkOption { type = types.str; };
      timezone = mkOption {
        type = types.str;
        default = "UTC";
        description = "IANA timezone used to format times displayed on tags.";
      };
      displays = mkOption {
        type = types.listOf open_epaper_link_display_type;
        default = [ ];
      };
    };
  };

  water_heater_type = types.submodule {
    options = {
      id = mkOption { type = id_type; };
      status_topic = mkOption { type = types.str; };
      command_topic = mkOption { type = types.str; };
      audience = mkOption { type = types.str; };
    };
  };

  hdmi_matrix_type = types.submodule {
    options = {
      id = mkOption { type = id_with_room_type; };
      addr = mkOption { type = types.str; };
    };
  };

  door_monitor_type = types.submodule {
    options = {
      room_name = mkOption { type = types.str; };
      door_topic = mkOption { type = types.str; };
      light_topic = mkOption { type = types.str; };
      scene_name = mkOption { type = types.str; };
      audience = mkOption { type = types.str; };
      rate_limit_secs = mkOption {
        type = types.int;
        default = 30;
        description = "Rate limit in seconds";
      };
    };
  };

  calendar_message_type = types.submodule {
    options = {
      topic = mkOption { type = types.str; };
      audience = mkOption { type = types.str; };
      message_title_format = mkOption {
        type = types.str;
        description = "Format string for message title, use {} for event summary";
      };
      message_label = mkOption { type = types.str; };
    };
  };

  presence_tracker_type = types.submodule {
    options = {
      id = mkOption { type = id_type; };
      topic = mkOption { type = types.str; };
    };
  };

  occupancy_sensor_type = types.submodule {
    options = {
      id = mkOption { type = id_with_room_type; };
      sensor_type = mkOption {
        type = types.enum [
          "Zigbee"
          "Zwave"
          "Msr2"
        ];
      };
      topic = mkOption { type = types.str; };
    };
  };

  night_mode_type = types.submodule {
    options = {
      id = mkOption { type = id_with_room_type; };
    };
  };

  presence_requirement_type = types.submodule {
    options = {
      presence_id = mkOption { type = id_type; };
      room = mkOption { type = types.str; };
    };
  };

  message_route_type = types.submodule {
    options = {
      audience = mkOption {
        type = types.listOf types.str;
        default = [ ];
      };
      priority = mkOption {
        type = types.listOf types.str;
        default = [ ];
        description = "List of priorities to match (Info, Important, Error, Emergency). Empty matches all.";
      };
      topic = mkOption { type = types.str; };
      presence_requirements = mkOption {
        type = types.listOf presence_requirement_type;
        default = [ ];
      };
    };
  };

  owntracks_audience_type = types.submodule {
    options = {
      locations = mkOption { type = types.str; };
      private = mkOption { type = types.str; };
    };
  };

  owntracks_source_type = types.submodule {
    options = {
      topic = mkOption { type = types.str; };
      id = mkOption { type = id_type; };
      name = mkOption { type = types.str; };
      audience = mkOption { type = owntracks_audience_type; };
      arrival_radius_m = mkOption {
        type = types.float;
        default = 50.0;
        description = "Extra padding in metres added to zone boundaries when testing arrival. Default 50.0 compensates for Google-sourced position inaccuracy.";
      };
      exit_radius_m = mkOption {
        type = types.float;
        default = 150.0;
        description = "Extra padding in metres for exit hysteresis. Prevents flapping as position wanders.";
      };
    };
  };

  config_type = types.submodule {
    options = {
      executor = mkOption {
        type = lib.types.nullOr executor_type;
        default = null;
      };
      # The http configuration is required: every deployment serves the
      # web frontend, and the per user ui config and mqtt topic
      # permissions depend on it. A deployment without it would silently
      # run headless with a dead web ui.
      http = mkOption { type = http_type; };
      # The UI configuration (views and profiles), in the view based
      # schema defined by robotica-common. Deliberately untyped: the
      # Rust deserializer is the single source of truth for the schema.
      ui = mkOption {
        type = lib.types.nullOr lib.types.attrs;
        default = null;
      };
      persistent_state = mkOption {
        type = persistent_state_type;
        default = { };
      };
      reminders = mkOption {
        type = reminders_type;
        default = { };
      };
      cars = mkOption { type = types.listOf car_type; };
      logging = mkOption { type = logging_type; };
      lifx = mkOption {
        type = lib.types.nullOr lifx_type;
        default = null;
      };
      lights = mkOption { type = types.listOf light_type; };
      strips = mkOption { type = types.listOf strip_type; };
      metrics = mkOption { type = types.listOf metric_type; };
      water_heaters = mkOption { type = types.listOf water_heater_type; };
      hdmi_matrices = mkOption { type = types.listOf hdmi_matrix_type; };
      door_monitors = mkOption { type = types.listOf door_monitor_type; };
      calendar_message = mkOption {
        type = types.nullOr calendar_message_type;
        default = null;
      };
      message_routes = mkOption {
        type = types.listOf message_route_type;
        default = [ ];
      };
      presence_trackers = mkOption { type = types.listOf presence_tracker_type; };
      occupancy_sensors = mkOption { type = types.listOf occupancy_sensor_type; };
      night_mode = mkOption { type = types.listOf night_mode_type; };
      owntracks = mkOption {
        type = types.listOf owntracks_source_type;
        default = [ ];
      };
      open_epaper_link = mkOption {
        type = lib.types.nullOr open_epaper_link_type;
        default = null;
      };
    };
  };

in
{
  options.services.robotica-backend = {
    enable = mkEnableOption "robotica-backend service";
    config = mkOption { type = config_type; };
    debug = mkOption { type = types.bool; };
    secrets = mkOption { type = types.path; };
    config_check_secrets = mkOption {
      type = types.path;
      default = default_check_secrets;
      description = ''
        Secrets file used by the build time configuration check. The
        real secrets file is only decrypted at activation time (e.g. by
        agenix), so the check instead merges this file, which should
        provide dummy values for the fields the secrets file provides.
        The default covers the fields this module does not generate;
        override it if your secrets file provides a different set. Each
        section must be complete, so that it still parses when the
        deployment does not configure that section.
      '';
    };
    data_dir = mkOption {
      type = types.str;
      default = "/var/lib/robotica";
    };
  };

  config = mkIf cfg.enable {
    users.users.robotica = {
      isSystemUser = true;
      description = "Robotica user";
      group = "robotica";
      createHome = true;
      home = "${cfg.data_dir}";
    };

    users.groups.robotica = { };

    systemd.services.robotica-backend = {
      wantedBy = [ "multi-user.target" ];
      after = [
        "network.target"
        "postgresql.service"
        "postgresql-setup.service"
        "influxdb2.service"
        "mosquitto.service"
      ];
      requires = [
        "postgresql-setup.service"
        "mosquitto.service"
      ];
      partOf = [
        "postgresql.service"
      ];
      serviceConfig = {
        User = "robotica";
        ExecStart = "${wrapper}/bin/robotica-backend";
      };
    };
  };
}
