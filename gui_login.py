# gui_login.py
import ttkbootstrap as ttk
from ttkbootstrap.constants import *
from tkinter import messagebox
from db_manager import DBManager

class LoginWindow(ttk.Toplevel):
    def __init__(self, parent, on_success_callback):
        super().__init__(parent)
        self.title("Conexión a MySQL")
        self.geometry("350x300")
        self.transient(parent)
        self.grab_set()

        self.on_success_callback = on_success_callback
        
        # Guardar credenciales para rellenar campos
        self.host_var = ttk.StringVar(value="localhost")
        self.port_var = ttk.StringVar(value="3306")
        self.user_var = ttk.StringVar(value="root")
        self.pass_var = ttk.StringVar()

        self.create_widgets()

    def create_widgets(self):
        frame = ttk.Frame(self, padding="20")
        frame.pack(fill=BOTH, expand=YES)

        ttk.Label(frame, text="Host:", font=("-size", 10)).pack(fill=X, pady=2)
        ttk.Entry(frame, textvariable=self.host_var).pack(fill=X, pady=2)

        ttk.Label(frame, text="Puerto:", font=("-size", 10)).pack(fill=X, pady=2)
        ttk.Entry(frame, textvariable=self.port_var).pack(fill=X, pady=2)

        ttk.Label(frame, text="Usuario:", font=("-size", 10)).pack(fill=X, pady=2)
        ttk.Entry(frame, textvariable=self.user_var).pack(fill=X, pady=2)

        ttk.Label(frame, text="Contraseña:", font=("-size", 10)).pack(fill=X, pady=2)
        ttk.Entry(frame, textvariable=self.pass_var, show="*").pack(fill=X, pady=2)
        
        ttk.Separator(frame, orient=HORIZONTAL).pack(fill=X, pady=15)
        
        self.status_label = ttk.Label(frame, text="", bootstyle="danger")
        self.status_label.pack(fill=X, pady=5)
        
        connect_btn = ttk.Button(frame, text="Conectar", bootstyle="success", command=self.attempt_login)
        connect_btn.pack(fill=X, pady=5)
    
    def attempt_login(self):
        host = self.host_var.get()
        port = self.port_var.get()
        user = self.user_var.get()
        password = self.pass_var.get()

        if not all([host, port, user]):
            messagebox.showerror("Error", "Todos los campos (excepto contraseña) son requeridos.")
            return

        self.status_label.config(text="Conectando...", bootstyle="info")
        self.update_idletasks()

        print("--- Intento de Conexión ---") # <-- AÑADIR ESTA LÍNEA
        print(f"Host: {host}, Puerto: {port}, Usuario: {user}") # <-- AÑADIR ESTA LÍNEA

        db_manager = DBManager()
        is_connected, message = db_manager.connect(host, user, password, int(port)) # Aseguramos que el puerto sea entero

        print(f"Resultado de la conexión: is_connected={is_connected}, message='{message}'") # <-- AÑADIR ESTA LÍNEA

        if is_connected:
            print("Conexión exitosa. Llamando a on_success_callback...") # <-- AÑADIR ESTA LÍNEA
            self.on_success_callback(db_manager, {'host': host, 'port': int(port), 'user': user, 'password': password})
            self.destroy()
        else:
            print("Fallo en la conexión. Mostrando mensaje de error.") # <-- AÑADIR ESTA LÍNEA
            self.status_label.config(text=message, bootstyle="danger")