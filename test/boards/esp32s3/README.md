ESP32-S3 Wi-Fi test
===================

1.  Connect the board to your computer through its USB-to-UART port.

2.  From the Feder repository root, enter your Wi-Fi network name and password
    at the prompts and build the test firmware.

    ~~~~ sh
    (
      printf 'Wi-Fi network name (SSID): '
      IFS= read -r WIFI_SSID || exit 1
      printf 'Wi-Fi password: '
      IFS= read -rs WIFI_PASSWORD || exit 1
      printf '\n'
      export WIFI_SSID WIFI_PASSWORD

      cd test/boards/esp32s3 || exit 1
      RUSTC="$(rustup which --toolchain esp rustc)" rustup run esp cargo build --locked
    )
    ~~~~

3.  Flash the firmware and open the serial monitor.

    ~~~~ sh
    mise run flash:esp32s3 -- test/boards/esp32s3/target/xtensa-esp32s3-espidf/debug/feder-esp32s3-board-test
    ~~~~

4.  Wait for the board to print its assigned IP address. Verify that the
    serial log shows the total free heap and largest free block for both
    internal RAM and PSRAM before the connection and again after the board
    gets an IP address.
