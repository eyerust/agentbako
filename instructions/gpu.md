# Graphics card

The box can use this machine's graphics cards: {names}. The owner's screen and other boxes use them too, and nothing limits graphics memory for each. When it runs out, use less, for example through smaller batches.

For NVIDIA, the driver's libraries come from the machine and `nvidia-smi` shows the card. Packages such as PyTorch bring their own CUDA. For other cards, install Mesa or ROCm in the project's setup script. Do not install a driver.
