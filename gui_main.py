# file: gui_main.py

import tkinter as tk
from tkinter import ttk, messagebox
from assets import ICON_ADD_BASE64, ICON_DELETE_BASE64

class UIManager:
    import tkinter as tk
import base64  # <--- 1. IMPORTA LA LIBRERÍA BASE64
from assets import ICON_ADD_BASE64, ICON_DELETE_BASE64

class UIManager:
    def __init__(self, root):
        self.root = root
        self.login_window = None
        self.db_list_window = None
        self.db_listbox = None
        self.create_db_entry = None
        
        # --- 2. FORMA MÁS ROBUSTA DE CARGAR ICONOS ---
        # Primero, decodificamos la cadena Base64 a bytes usando la librería de Python.
        try:
            add_icon_data = base64.b64decode(ICON_ADD_BASE64)
            delete_icon_data = base64.b64decode(ICON_DELETE_BASE64)
            
            # Luego, le pasamos los bytes decodificados a PhotoImage.
            self.add_icon = tk.PhotoImage(data=add_icon_data)
            self.delete_icon = tk.PhotoImage(data=delete_icon_data)
        except Exception as e:
            # Si algo sale mal aquí, sabremos que es un problema con los datos.
            # En ese caso, la app funcionará sin iconos.
            print(f"ADVERTENCIA: No se pudieron cargar los iconos: {e}")
            self.add_icon = None
            self.delete_icon = None

    # ... (show_login_window sigue igual)
    def show_login_window(self, login_callback):
        self.root.title("Conexión a Base de Datos")
        self.root.geometry("350x200")
        self.root.resizable(False, False)
        frame = ttk.Frame(self.root, padding="20")
        frame.pack(fill=tk.BOTH, expand=True)
        ttk.Label(frame, text="Servidor (IP/localhost):").grid(row=0, column=0, sticky="w", pady=5)
        server_entry = ttk.Entry(frame, width=30)
        server_entry.grid(row=0, column=1, pady=5)
        server_entry.insert(0, "localhost")
        ttk.Label(frame, text="Usuario:").grid(row=1, column=0, sticky="w", pady=5)
        user_entry = ttk.Entry(frame, width=30)
        user_entry.grid(row=1, column=1, pady=5)
        user_entry.insert(0, "root")
        ttk.Label(frame, text="Contraseña:").grid(row=2, column=0, sticky="w", pady=5)
        password_entry = ttk.Entry(frame, show="*", width=30)
        password_entry.grid(row=2, column=1, pady=5)
        login_button = ttk.Button(frame, text="Conectar", command=lambda: login_callback(server_entry.get(), user_entry.get(), password_entry.get()))
        login_button.grid(row=3, column=0, columnspan=2, pady=20)
        server_entry.focus()
        self.root.mainloop()

    # --- MÉTODO MODIFICADO Y MEJORADO ---
    def show_db_list_window(self, host, databases, search_callback, create_callback, delete_callback, on_close_callback):
        self.db_list_window = tk.Toplevel(self.root)
        self.db_list_window.title("Manejador de Bases de Datos")
        self.db_list_window.geometry("500x550")
        self.db_list_window.minsize(400, 300)

        main_frame = ttk.Frame(self.db_list_window, padding="10")
        main_frame.pack(fill=tk.BOTH, expand=True)
        
        # --- Frame para crear ---
        create_frame = ttk.LabelFrame(main_frame, text="Nueva Base de Datos", padding=10)
        create_frame.pack(fill=tk.X, pady=(0, 10))
        self.create_db_entry = ttk.Entry(create_frame)
        self.create_db_entry.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 10))
        create_button = ttk.Button(
            create_frame, text=" Crear", image=self.add_icon, compound=tk.LEFT,
            command=lambda: create_callback(self.create_db_entry.get())
        )
        create_button.pack(side=tk.LEFT)

        # --- Frame para la lista y acciones ---
        list_actions_frame = ttk.LabelFrame(main_frame, text=f"Bases de Datos en '{host}'", padding=10)
        list_actions_frame.pack(fill=tk.BOTH, expand=True)

        # Toolbar con buscador y botón de eliminar
        toolbar = ttk.Frame(list_actions_frame)
        toolbar.pack(fill=tk.X, pady=(0, 5))
        search_entry = ttk.Entry(toolbar)
        search_entry.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 10))
        search_entry.bind("<KeyRelease>", lambda e: search_callback(search_entry.get()))
        delete_button = ttk.Button(
            toolbar, text=" Eliminar", image=self.delete_icon, compound=tk.LEFT,
            command=delete_callback # Ya no necesita lambda
        )
        delete_button.pack(side=tk.LEFT)

        # Listbox con scroll y selección múltiple
        listbox_frame = ttk.Frame(list_actions_frame)
        listbox_frame.pack(fill=tk.BOTH, expand=True)
        self.db_listbox = tk.Listbox(listbox_frame, selectmode=tk.EXTENDED) # Habilitar selección múltiple
        scrollbar = ttk.Scrollbar(listbox_frame, orient=tk.VERTICAL, command=self.db_listbox.yview)
        self.db_listbox.config(yscrollcommand=scrollbar.set)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)
        self.db_listbox.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        
        self.update_db_list(databases)
        self.db_list_window.protocol("WM_DELETE_WINDOW", on_close_callback)

    # --- NUEVO MÉTODO ---
    def get_selected_dbs(self):
        """Devuelve una lista con los nombres de las BD seleccionadas."""
        if not self.db_listbox:
            return []
        selected_indices = self.db_listbox.curselection()
        return [self.db_listbox.get(i) for i in selected_indices]

    # --- NUEVO MÉTODO ---
    def show_confirmation(self, title, message):
        """Muestra un diálogo de confirmación y devuelve True (Sí) o False (No)."""
        return messagebox.askyesno(title, message)

    # (el resto de los métodos permanecen igual)
    def update_db_list(self, databases):
        if self.db_listbox:
            self.db_listbox.delete(0, tk.END)
            for db in databases:
                self.db_listbox.insert(tk.END, db)

    def clear_create_entry(self):
        if self.create_db_entry:
            self.create_db_entry.delete(0, tk.END)

    def close_login_window(self):
        self.root.withdraw()

    def show_info(self, title, message):
        messagebox.showinfo(title, message)

    def show_error(self, title, message):
        messagebox.showerror(title, message)